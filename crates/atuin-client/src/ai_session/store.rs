use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::time::Duration;

use atuin_common::encryption::paseto_v4::{EncryptedData, Key};
use atuin_common::harnesstools::session::synthetic::SYNTHETIC;
use atuin_common::harnesstools::session::{Content, Role};
use atuin_domain::record::{
    HostId, Record, RecordId, RecordIdx, RecordSeriesKey, RecordTag, RecordVersion,
};
use itertools::Itertools as _;
use tokio::time::MissedTickBehavior;
use tracing::{debug, info, warn};
use typed_builder::TypedBuilder;

use crate::ai_session::database::{
    AiSessionDatabase, AppendedBatch, AppendedRecord, DbError, LegacyStoreRecord, PreparedMessage,
    StoredThreadRecord, SyncedThreadEntry, ThreadPayload,
};
use crate::ai_session::{HarnessKind, Message};
use crate::legacy_migration::{LegacyMigrationProgress, retire_database};
use crate::record::classify::{DecryptionKey, decrypt_or_skip};
use crate::record::decode::map_parallel;
use crate::record::sqlite_store::{LegacyDatabase, LegacyPageCursor, RecordMeta, SqliteStore};
use crate::record::stored::StoredState;
use crate::record::{SkipReason, SkippedRecord};

/// The zstd compression level for v2+ record payloads.
const RECORD_ZSTD_LEVEL: i32 = 3;

/// Number of legacy encrypted `ai-session` rows migrated per transaction.
const MIGRATE_PAGE: u64 = 2048;

/// Minimum batch size before [`AiSessionStore::push_all`] prepares messages across worker threads.
const PARALLEL_PREPARE_THRESHOLD: usize = 64;

/// How often [`AiSessionStore::maintain`] moves and packs message content.
const MAINTENANCE_PERIOD: Duration = Duration::from_mins(1);

/// Whether [`AiSessionStore::maintain`] has tried the pending compaction since it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompactionAttempt {
    NotYet,
    Made,
}

/// High-level handle for storing, loading, and migrating `ai-session` thread records.
#[derive(Debug, Clone, TypedBuilder)]
pub struct AiSessionStore {
    store: SqliteStore,
    db: AiSessionDatabase,
    host_id: HostId,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiSessionRecord {
    Message(Message),
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("empty thread record")]
    Empty,
    #[error("unknown thread record kind {0}")]
    UnknownKind(u8),
    #[error("unknown thread record version {}", .0.as_str())]
    UnknownVersion(RecordVersion),
    /// Only written by builds from before records stored the session's id.
    #[error("thread record version {} is no longer read", .0.as_str())]
    Retired(RecordVersion),
    /// The body names a variant of one of the message's enums that this build doesn't know,
    /// because a newer build added the variant.
    #[error("thread record body holds a variant that this build doesn't know: {0}")]
    UnknownVariant(#[source] rmp_serde::decode::Error),
    #[error("failed to decode thread record body: {0}")]
    Body(#[source] rmp_serde::decode::Error),
    #[error("failed to decompress thread record body: {0}")]
    Decompress(#[source] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error(transparent)]
    Store(#[from] eyre::Report),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Errors returned by [`AiSessionStore::load`] and [`AiSessionStore::page`].
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error(transparent)]
    Db(#[from] DbError),
}

/// A record that [`AiSessionStore::load`] or [`AiSessionStore::page`] read from `store.db`.
#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    /// The decoded message, with its capturing host taken from the record envelope.
    Message(Box<Message>),
    /// The record is absent from `store.db`.
    ///
    /// Only [`AiSessionStore::load`] returns this variant.
    Missing,
    /// The record is stored but can't be read yet. A newer build or a different encryption key
    /// is needed to read the record, or the legacy migration hasn't decoded the record yet.
    Held,
    /// The record is stored and permanently skipped because the record belongs to another tag,
    /// uses retired version `v0`, failed decoding, or is a Claude Code `api-request-blob`.
    Skipped,
}

/// Summary counts returned by [`AiSessionStore::migrate_legacy_records`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LegacyMigrationStats {
    pub migrated: u64,
    pub skipped: u64,
    pub log_only: u64,
    pub checkpoints_copied: u64,
}

impl AiSessionRecord {
    const MESSAGE_KIND: u8 = 0;

    /// Returns whether `kind` identifies an AI session record variant that this build can decode.
    #[must_use]
    pub(crate) const fn is_known_kind(kind: u8) -> bool {
        kind == Self::MESSAGE_KIND
    }

    /// Baseline wire version for compressed positional msgpack message records.
    pub const VERSION: RecordVersion = RecordVersion::V2;

    /// Returns the wire version for this record based on the harnesses, fields, and content blocks
    /// that this record carries.
    #[must_use]
    pub fn version(&self) -> RecordVersion {
        match self {
            Self::Message(msg) => Self::version_for(msg),
        }
    }

    /// Computes the wire [`RecordVersion`] for `msg` from a shared reference.
    #[must_use]
    pub(super) fn version_for(msg: &Message) -> RecordVersion {
        let harnesses = [Some(msg.session.harness), msg.parent.as_ref().map(|p| p.harness)];
        let v4_knows = |h: HarnessKind| {
            matches!(
                h,
                HarnessKind::Unknown
                    | HarnessKind::ClaudeCode
                    | HarnessKind::Codex
                    | HarnessKind::Copilot
                    | HarnessKind::Opencode
                    | HarnessKind::Pi
                    | HarnessKind::Omp
                    | HarnessKind::Grok
            )
        };
        let v5_knows = |c: &Content| match c {
            Content::Text(_)
            | Content::Reasoning(_)
            | Content::ToolUse(_)
            | Content::ToolResult(_)
            | Content::Other(_)
            | Content::ReasoningSummary { .. }
            | Content::Summary(_)
            | Content::Error(_)
            | Content::Patch(_) => true,
            Content::Unknown(_) => false,
        };
        if !msg.content.iter().all(v5_knows) {
            RecordVersion::V6
        } else if !harnesses.into_iter().flatten().all(v4_knows) {
            RecordVersion::V5
        } else if harnesses.into_iter().flatten().any(|h| h == HarnessKind::Grok) {
            RecordVersion::V4
        } else if harnesses.into_iter().flatten().any(|h| h == HarnessKind::Omp)
            || msg.provider.is_some()
        {
            RecordVersion::V3
        } else {
            Self::VERSION
        }
    }

    /// Encodes this record for its [`Self::version`].
    #[must_use]
    pub fn serialize(&self) -> Vec<u8> {
        self.serialize_for_version(&self.version())
    }

    /// Encodes this record for wire `version`.
    ///
    /// Writes `[MESSAGE_KIND]` followed by uncompressed positional msgpack for
    /// [`RecordVersion::V1`], and `[MESSAGE_KIND]` followed by zstd-compressed positional msgpack
    /// for [`RecordVersion::V2`] through [`RecordVersion::V6`].
    #[must_use]
    pub fn serialize_for_version(&self, version: &RecordVersion) -> Vec<u8> {
        match self {
            Self::Message(msg) => match version {
                RecordVersion::V1 => {
                    let mut out = vec![Self::MESSAGE_KIND];
                    rmp_serde::encode::write(&mut out, msg)
                        .expect("Message is always serializable");
                    out
                }
                _ => {
                    let mut encoder =
                        zstd::stream::Encoder::new(vec![Self::MESSAGE_KIND], RECORD_ZSTD_LEVEL)
                            .expect("creating an in-memory zstd encoder cannot fail");
                    rmp_serde::encode::write(&mut encoder, msg)
                        .expect("Message is always serializable");
                    encoder.finish().expect("finishing an in-memory zstd stream cannot fail")
                }
            },
        }
    }

    /// Decodes a wire payload written for `version` back into an [`AiSessionRecord`].
    pub fn deserialize(bytes: &[u8], version: &RecordVersion) -> Result<Self, DecodeError> {
        let (&kind, body) = bytes.split_first().ok_or(DecodeError::Empty)?;
        if kind != Self::MESSAGE_KIND {
            return Err(DecodeError::UnknownKind(kind));
        }

        match version {
            RecordVersion::V0 => Err(DecodeError::Retired(RecordVersion::V0)),
            RecordVersion::V1 => Self::decode_body(body),
            RecordVersion::V2
            | RecordVersion::V3
            | RecordVersion::V4
            | RecordVersion::V5
            | RecordVersion::V6 => {
                let body = zstd::stream::decode_all(body).map_err(DecodeError::Decompress)?;
                Self::decode_body(&body)
            }
            other @ RecordVersion::Other(_) => Err(DecodeError::UnknownVersion(other.clone())),
        }
    }

    /// Decodes the positional msgpack `body` of a message record.
    fn decode_body(body: &[u8]) -> Result<Self, DecodeError> {
        rmp_serde::from_slice(body).map(Self::Message).map_err(|err| match &err {
            // `serde::de::Error::unknown_variant` reports every variant that a derived
            // `Deserialize` doesn't know with this message.
            rmp_serde::decode::Error::Syntax(message) if message.starts_with("unknown variant") => {
                DecodeError::UnknownVariant(err)
            }
            _ => DecodeError::Body(err),
        })
    }

    /// Decrypts, classifies, and prepares a synced `ai-session` record for transactional storage.
    pub fn decode_synced_record(
        record: Record<EncryptedData>,
        key: &DecryptionKey,
    ) -> Result<SyncedThreadEntry, DbError> {
        match decode_encrypted_record(record, key) {
            DecodedSyncedRecord::Message { meta, message } => Ok(SyncedThreadEntry::Message {
                meta,
                prepared: Box::new(PreparedMessage::new(message)?),
            }),
            DecodedSyncedRecord::LogOnly(meta) => Ok(SyncedThreadEntry::LogOnly(meta)),
            DecodedSyncedRecord::Skipped(skipped) => Ok(SyncedThreadEntry::Skipped(skipped)),
        }
    }
}

impl AiSessionStore {
    /// Returns the local host id that this store writes under.
    #[must_use]
    pub const fn host_id(&self) -> HostId {
        self.host_id
    }

    /// Returns the underlying [`AiSessionDatabase`] handle.
    #[must_use]
    pub const fn db(&self) -> &AiSessionDatabase {
        &self.db
    }

    /// Keeps the stored message content compact, until the returned future is dropped.
    ///
    /// Every minute, moves the per-row zstd content of earlier builds to smolqlite and packs the
    /// sessions that went idle. If a compaction is pending, a run instead packs every stored
    /// message and then compacts the store. `maintain` tries the compaction at most once, so a
    /// compaction that fails will stay pending until `maintain` starts again. Returns at once if
    /// the store is read-only.
    pub async fn maintain(&self) {
        if self.db.is_read_only() {
            return;
        }
        let mut attempt = CompactionAttempt::NotYet;
        let mut due = tokio::time::interval(MAINTENANCE_PERIOD);
        due.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            due.tick().await;
            if let Err(err) = self.upkeep(&mut attempt).await {
                warn!(?err, retry_in = ?MAINTENANCE_PERIOD, "thread maintenance failed");
            }
        }
    }

    /// Packs every stored message and compacts the store once if a compaction is pending and
    /// `attempt` allows one. Otherwise, moves and packs the stored message content.
    async fn upkeep(&self, attempt: &mut CompactionAttempt) -> Result<(), DbError> {
        if *attempt == CompactionAttempt::Made || !self.db.has_pending_compaction().await? {
            return self.db.move_and_pack().await;
        }
        self.db.pack_all_messages().await?;
        *attempt = CompactionAttempt::Made;
        self.compact_after_packing().await;
        Ok(())
    }

    /// Compacts the store after every stored message has been packed, and clears the pending
    /// compaction if the compaction succeeds.
    ///
    /// Packing every message also packs the sessions that got new messages after the compaction
    /// became pending, so that the compaction also returns the space of those sessions.
    async fn compact_after_packing(&self) {
        if let Err(err) = self.store.compact().await {
            warn!(
                ?err,
                "failed to compact the store after packing every thread message, so the \
                 compaction stays pending"
            );
            return;
        }
        info!("compacted the store after packing every thread message");
        if let Err(err) = self.db.clear_pending_compaction().await {
            warn!(?err, "failed to record that the compaction of the store is done");
        }
    }

    /// Returns whether this store already holds a record with `id`.
    pub async fn holds(&self, id: RecordId) -> Result<bool, PushError> {
        Ok(self.store.contains(id).await?)
    }

    /// Stores `msg` in this host's `ai-session` series and derived thread tables in one
    /// transaction.
    pub async fn push(&self, msg: Message) -> Result<AppendedRecord, PushError> {
        let prepared = PreparedMessage::new(msg)?;
        let mut batch = self.db.append_records(self.host_id, vec![prepared]).await?;
        Ok(batch.records.pop().expect("append_records returns one result per prepared message"))
    }

    /// Stores each message in `msgs` in order in this host's `ai-session` series and derived
    /// thread tables in one transaction, and hands the messages back with the outcome of each.
    pub async fn push_all(&self, msgs: Vec<Message>) -> Result<AppendedBatch, PushError> {
        let prepared = if msgs.len() >= PARALLEL_PREPARE_THRESHOLD {
            map_parallel(msgs, PreparedMessage::new)
                .await
                .into_iter()
                .collect::<Result<Vec<_>, DbError>>()?
        } else {
            msgs.into_iter().map(PreparedMessage::new).collect::<Result<Vec<_>, DbError>>()?
        };
        Ok(self.db.append_records(self.host_id, prepared).await?)
    }

    /// Returns each unique id in `ids` in the caller's order, paired with its loaded state.
    pub async fn load(&self, ids: &[RecordId]) -> Result<Vec<(RecordId, Loaded)>, LoadError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let records = self.db.load_records_by_ids(ids).await?;
        let mut stored: HashMap<RecordId, Loaded> =
            records.into_iter().map(|record| (record.meta.id, loaded(record))).collect();
        Ok(ids
            .iter()
            .unique()
            .map(|&id| (id, stored.remove(&id).unwrap_or(Loaded::Missing)))
            .collect())
    }

    /// Returns up to `limit` records of `series` within `range`, ordered by ascending index.
    ///
    /// Indices that are absent from this store are omitted from the returned vector.
    pub async fn page(
        &self,
        series: &RecordSeriesKey,
        range: Range<RecordIdx>,
        limit: u64,
    ) -> Result<Vec<(RecordIdx, RecordId, Loaded)>, LoadError> {
        if range.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let records = self.db.page_records(series, range, limit).await?;
        Ok(records
            .into_iter()
            .map(|record| (record.meta.idx, record.meta.id, loaded(record)))
            .collect())
    }

    /// Returns whether this store still contains any legacy encrypted `ai-session` rows.
    pub async fn has_legacy_encrypted_records(&self) -> Result<bool, DbError> {
        self.db.has_legacy_encrypted_ai_sessions().await
    }

    /// Returns whether [`Self::migrate_legacy_records`] has any work to do, apart from importing
    /// legacy sidecars.
    pub async fn needs_migration(&self) -> Result<bool, DbError> {
        self.db.needs_migration().await
    }

    /// Migrates legacy thread state and encrypted `ai-session` rows into `store.db`.
    ///
    /// Copies checkpoints from each of `legacy_sidecars` that exists, in order, and decodes the
    /// remaining legacy encrypted `ai-session` rows under `key` into `thread_messages`. An earlier
    /// sidecar's checkpoint wins over a later one's. Corrupt legacy sidecar files are skipped with
    /// a warning. Once all migration pages succeed, the store records that the sidecars were
    /// imported, so that later migrations skip them. Each sidecar then moves into the `legacy/`
    /// folder beside it. Builds the search indexes if they don't cover every stored thread yet.
    /// If a compaction is pending, packs every stored message before it compacts the store. For
    /// example, storing migrated messages leaves a compaction pending.
    ///
    /// Each page of decoded rows advances `progress`.
    pub async fn migrate_legacy_records(
        &self,
        key: &Key,
        legacy_sidecars: &[PathBuf],
        progress: Option<&LegacyMigrationProgress>,
    ) -> Result<LegacyMigrationStats, DbError> {
        let mut stats = LegacyMigrationStats::default();

        for legacy_path in legacy_sidecars {
            stats.checkpoints_copied += self.db.copy_checkpoints_from(legacy_path).await?;
        }

        if self.has_legacy_encrypted_records().await? {
            let key = DecryptionKey::new(key.clone());

            let mut cursor = None;
            loop {
                let page = self
                    .db
                    .next_legacy_encrypted_ai_sessions(cursor.as_ref(), MIGRATE_PAGE)
                    .await?;
                let page_len = page.len() as u64;
                let Some(next_cursor) = LegacyPageCursor::after_page(&page) else {
                    break;
                };
                cursor = Some(next_cursor);

                let key = key.clone();
                let decoded = map_parallel(page, move |legacy_row| match legacy_row {
                    LegacyStoreRecord::Encrypted(record) => {
                        AiSessionRecord::decode_synced_record(record, &key)
                    }
                    LegacyStoreRecord::Malformed(meta) => Ok(SyncedThreadEntry::Skipped(
                        SkippedRecord::from_meta(meta, SkipReason::Corrupt),
                    )),
                })
                .await
                .into_iter()
                .collect::<Result<Vec<_>, DbError>>()?;

                let page_stats = self.db.apply_legacy_migration_page(decoded).await?;
                stats.migrated += page_stats.migrated;
                stats.skipped += page_stats.skipped;
                stats.log_only += page_stats.log_only;

                if let Some(progress) = progress {
                    progress.advance(page_len);
                }
            }
        }

        if !legacy_sidecars.is_empty() {
            self.store.mark_legacy_database_imported(LegacyDatabase::Threads).await?;
            for sidecar in legacy_sidecars {
                retire_database(sidecar).await;
            }
        }

        if !self.db.search_index_ready().await? {
            info!("building the thread search indexes");
            self.db.rebuild_derived().await?;
        }

        // The migration packs every message before it compacts the store, so that the compaction
        // also returns the space that the raw message content held. Maintenance runs only in the
        // daemon, so the migration packs the messages itself when it runs in a command.
        if self.db.has_pending_compaction().await? {
            match self.db.pack_all_messages().await {
                Ok(()) => self.compact_after_packing().await,
                Err(err) => warn!(
                    ?err,
                    "failed to pack the stored threads before compacting the store, so the \
                     compaction stays pending"
                ),
            }
        } else if stats.migrated > 0 || stats.skipped > 0 || stats.log_only > 0 {
            self.store.compact_after_legacy_migration().await;
        }

        Ok(stats)
    }
}

/// Decoded classification of an encrypted `ai-session` record before [`PreparedMessage`]
/// construction.
#[expect(clippy::large_enum_variant)]
enum DecodedSyncedRecord {
    Message {
        meta: RecordMeta,
        message: Message,
    },
    LogOnly(RecordMeta),
    Skipped(SkippedRecord),
}

fn has_unknown_harness(msg: &Message) -> bool {
    msg.session.harness == HarnessKind::Unknown
        || msg.parent.as_ref().is_some_and(|parent| parent.harness == HarnessKind::Unknown)
}

fn has_unknown_content(msg: &Message) -> bool {
    msg.content.iter().any(|block| matches!(block, Content::Unknown(_)))
}

fn decode_encrypted_record(
    record: Record<EncryptedData>,
    key: &DecryptionKey,
) -> DecodedSyncedRecord {
    if record.tag != RecordTag::AiSession {
        return DecodedSyncedRecord::LogOnly(RecordMeta::from_owned_record(record));
    }

    let record = match decrypt_or_skip(record, key) {
        Ok(record) => record,
        Err(skipped) => return DecodedSyncedRecord::Skipped(skipped),
    };

    if record.version == RecordVersion::V0 {
        debug!(id = %record.id.0, "storing retired v0 ai-session record as log-only");
        return DecodedSyncedRecord::LogOnly(RecordMeta::from_owned_record(record));
    }

    let Some(&kind) = record.data.0.first() else {
        warn!(id = %record.id.0, "ai-session record payload is empty; skipping as corrupt");
        return DecodedSyncedRecord::Skipped(SkippedRecord::from_owned_record(
            record,
            SkipReason::Corrupt,
        ));
    };
    if !AiSessionRecord::is_known_kind(kind) {
        warn!(
            id = %record.id.0,
            kind,
            "ai-session record uses an unknown kind byte; skipping as unknown_version"
        );
        return DecodedSyncedRecord::Skipped(SkippedRecord::from_owned_record(
            record,
            SkipReason::UnknownVersion,
        ));
    }

    let AiSessionRecord::Message(mut msg) =
        match AiSessionRecord::deserialize(&record.data.0, &record.version) {
            Ok(decoded) => decoded,
            Err(err @ DecodeError::UnknownVariant(_)) => {
                warn!(
                    ?err,
                    id = %record.id.0,
                    "ai-session record holds a variant that this build doesn't know; skipping as \
                     unknown_version"
                );
                return DecodedSyncedRecord::Skipped(SkippedRecord::from_owned_record(
                    record,
                    SkipReason::UnknownVersion,
                ));
            }
            Err(err) => {
                warn!(
                    ?err,
                    id = %record.id.0,
                    "failed to deserialize ai-session record; skipping as corrupt"
                );
                return DecodedSyncedRecord::Skipped(SkippedRecord::from_owned_record(
                    record,
                    SkipReason::Corrupt,
                ));
            }
        };

    if has_unknown_harness(&msg) || has_unknown_content(&msg) {
        warn!(
            id = %record.id.0,
            "ai-session record holds an unknown harness or content block; skipping as \
             unknown_version"
        );
        return DecodedSyncedRecord::Skipped(SkippedRecord::from_owned_record(
            record,
            SkipReason::UnknownVersion,
        ));
    }

    if is_api_request_blob(&msg) {
        debug!(id = %record.id.0, "storing Claude Code api-request-blob row as log-only");
        return DecodedSyncedRecord::LogOnly(RecordMeta::from_owned_record(record));
    }

    msg.host = Some(record.host.id);
    DecodedSyncedRecord::Message {
        meta: RecordMeta::from_owned_record(record),
        message: msg,
    }
}

/// Classifies a stored thread record for [`AiSessionStore::load`] and [`AiSessionStore::page`].
fn loaded(record: StoredThreadRecord) -> Loaded {
    if record.meta.tag != RecordTag::AiSession {
        return Loaded::Skipped;
    }
    match record.state {
        StoredState::Decoded(ThreadPayload::Message(msg)) if has_unknown_content(&msg) => {
            Loaded::Held
        }
        StoredState::Decoded(ThreadPayload::Message(msg)) => Loaded::Message(msg),
        StoredState::Decoded(ThreadPayload::LogOnly)
        | StoredState::Skipped(SkipReason::Corrupt) => Loaded::Skipped,
        StoredState::Skipped(SkipReason::WrongKey | SkipReason::UnknownVersion)
        | StoredState::Pending => Loaded::Held,
    }
}

/// A row capture made, before it knew better, of a Claude Code `api-request-blob` (2.1.300+): a
/// message of an API request as sent, repeating the conversation. Such a line has no uuid, so its
/// row has a synthetic id and no parent; title rows, the other id-less lines, have a role of their
/// own. It has no `cwd` either, which every line atuin writes into a transcript has, even one
/// whose row has a synthetic id and no parent (a row continued from another harness).
fn is_api_request_blob(msg: &Message) -> bool {
    msg.session.harness == HarnessKind::ClaudeCode
        && msg.source_id.as_ref().starts_with(SYNTHETIC)
        && msg.parent_source_id.is_none()
        && msg.cwd.is_none()
        && matches!(msg.role, Role::User | Role::Assistant | Role::System | Role::Tool)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use atuin_common::encryption::paseto_v4::EncryptedData;
    use atuin_common::harnesstools::session::{
        Change, Checkpoint, Content, FilePatch, Hunk, ParentKind, Patch, Role, StopReason,
        TitleChange, TitleSource, ToolCallId, ToolResult, ToolUse, UnknownBlock, Usage,
    };
    use atuin_domain::record::{DecryptedData, Host, HostId};
    use futures::TryStreamExt;
    use jiff::Timestamp;
    use proptest::prelude::*;
    use rstest::{fixture, rstest};

    use super::{
        AiSessionRecord, AiSessionStore, CompactionAttempt, Key, LegacyMigrationProgress,
        LegacyMigrationStats, Loaded, Record, RecordId, RecordSeriesKey, RecordTag, RecordVersion,
        SqliteStore,
    };
    use crate::ai_session::{
        AiSessionDatabase, Appended, AtuinSessionId, HarnessKind, HarnessSession, MAX_ROW_TOKENS,
        Message, NativeSessionId, PreparedMessage, SearchTerms, SessionFilter, SourceId,
        SyncedThreadEntry,
    };
    use crate::legacy_migration::test_support::in_legacy;
    use crate::record::classify::DecryptionKey;
    use crate::record::sqlite_store::{LegacyDatabase, RecordMeta};
    use crate::record::stored::StoredState;
    use crate::record::{SkipReason, SkippedRecord};
    use crate::settings::test_local_timeout;

    fn hid() -> HostId {
        HostId(atuin_common::utils::uuid_v7())
    }

    fn key() -> Key {
        Key::from([0u8; 32])
    }

    fn sample_message() -> Message {
        Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(HarnessSession {
                harness: HarnessKind::ClaudeCode,
                session: NativeSessionId::from("native-session".to_owned()),
            })
            .source_id(SourceId::from("source-id".to_owned()))
            .timestamp(Timestamp::UNIX_EPOCH)
            .role(Role::User)
            .content(vec![Content::Text("hello".to_owned())])
            .build()
    }

    fn message_in(session: &HarnessSession, index: i64, text: &str) -> Message {
        Message::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .session(session.clone())
            .source_id(SourceId::from(format!("source-{index}")))
            .timestamp(Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(index))
            .role(Role::User)
            .content(vec![Content::Text(text.to_owned())])
            .build()
    }

    fn sample_handle() -> HarnessSession {
        HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from("ordered-session".to_owned()),
        }
    }

    fn session_named(name: &str) -> HarnessSession {
        HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from(name.to_owned()),
        }
    }

    struct TestStore {
        store: SqliteStore,
        db: AiSessionDatabase,
        session_store: AiSessionStore,
    }

    async fn make_store() -> TestStore {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        let session_store =
            AiSessionStore::builder().store(store.clone()).db(db.clone()).host_id(hid()).build();
        TestStore {
            store,
            db,
            session_store,
        }
    }

    #[derive(Debug, PartialEq, Eq, sqlx::FromRow)]
    struct StoreRowState {
        has_legacy_payload: bool,
        skipped: Option<String>,
    }

    async fn inspect_store_row(store: &SqliteStore, id: RecordId) -> StoreRowState {
        atuin_common::db::query_as(
            "SELECT p.record_id IS NOT NULL AS has_legacy_payload, s.skipped
             FROM store s
             LEFT JOIN legacy_store_payloads p ON p.record_id = s.id
             WHERE s.id = ?1",
        )
        .bind(id.0.as_bytes().as_slice())
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap()
    }

    fn encrypted_record(
        id: RecordId,
        host_id: HostId,
        idx: u64,
        version: RecordVersion,
        payload: Vec<u8>,
        key: &Key,
    ) -> Record<EncryptedData> {
        Record::builder()
            .id(id)
            .host(Host::new(host_id))
            .idx(idx)
            .tag(RecordTag::AiSession)
            .version(version)
            .data(DecryptedData(payload))
            .build()
            .encrypt(key)
    }

    /// A V5 record of a message whose session names a harness that this build doesn't know.
    fn unknown_harness_record(host_id: HostId, key: &Key) -> Record<EncryptedData> {
        let mut msg = sample_message();
        msg.session.harness = HarnessKind::Amp;
        let body = replace_msgpack_str(&rmp_serde::to_vec(&msg).unwrap(), "Amp", "FutureAgent");
        let mut payload = vec![0];
        payload.extend(zstd::bulk::compress(&body, 3).unwrap());
        encrypted_record(msg.id, host_id, 0, RecordVersion::V5, payload, key)
    }

    /// A V5 row that was skipped for an unknown harness is deleted by the retry after an upgrade,
    /// and its series is queued for download, so that the upgraded build decodes the record again.
    #[rstest]
    #[tokio::test]
    async fn an_unknown_harness_row_is_retried_after_an_upgrade() {
        let TestStore { store, db, .. } = make_store().await;
        let host_id = hid();
        let active_key = key();
        let record = unknown_harness_record(host_id, &active_key);
        let id = record.id;
        let active_key = DecryptionKey::new(active_key);
        let decode = |record| AiSessionRecord::decode_synced_record(record, &active_key).unwrap();
        db.apply_synced_page(vec![decode(record.clone())]).await.unwrap();
        assert_eq!(inspect_store_row(&store, id).await.skipped.as_deref(), Some("unknown_version"));

        assert_eq!(store.retry_unknown_versions_if_decoder_changed().await.unwrap(), 1);

        assert_eq!(
            store.last_idx(&RecordSeriesKey::new(host_id, RecordTag::AiSession)).await.unwrap(),
            None
        );
        assert_eq!(store.retry_series().await.unwrap(), vec![RecordSeriesKey::new(
            host_id,
            RecordTag::AiSession
        )]);
        let downloaded_again = decode(record);
        assert!(
            matches!(&downloaded_again, SyncedThreadEntry::Skipped(skipped) if skipped.id == id),
            "this build still doesn't know the harness: {downloaded_again:?}"
        );
        db.apply_synced_page(vec![downloaded_again]).await.unwrap();
        assert_eq!(inspect_store_row(&store, id).await.skipped.as_deref(), Some("unknown_version"));
    }

    fn replace_msgpack_str(body: &[u8], from: &str, to: &str) -> Vec<u8> {
        let needle = rmp_serde::to_vec(from).unwrap();
        let replacement = rmp_serde::to_vec(to).unwrap();
        let at = body.windows(needle.len()).position(|w| w == needle.as_slice()).unwrap();
        let mut out = Vec::with_capacity(body.len() - needle.len() + replacement.len());
        out.extend_from_slice(&body[..at]);
        out.extend_from_slice(&replacement);
        out.extend_from_slice(&body[at + needle.len()..]);
        out
    }

    fn arb_content() -> impl Strategy<Value = Content> {
        "[a-zA-Z0-9 ]{0,16}".prop_map(Content::Text)
    }

    fn arb_message() -> impl Strategy<Value = Message> {
        ("[a-z0-9]{1,8}", "[a-z0-9]{1,8}", proptest::collection::vec(arb_content(), 0..3)).prop_map(
            |(native_session, source_id, content)| {
                Message::builder()
                    .id(RecordId(atuin_common::utils::uuid_v7()))
                    .session(HarnessSession {
                        harness: HarnessKind::ClaudeCode,
                        session: NativeSessionId::from(native_session),
                    })
                    .source_id(SourceId::from(source_id))
                    .timestamp(Timestamp::UNIX_EPOCH)
                    .role(Role::User)
                    .content(content)
                    .build()
            },
        )
    }

    fn with_patch() -> Message {
        let mut msg = sample_message();
        msg.role = Role::Tool;
        msg.content = vec![Content::Patch(Patch {
            call: "toolu_1".to_owned().into(),
            files: vec![FilePatch {
                path: "/w/a.rs".to_owned(),
                change: Change::Update,
                moved_to: None,
                hunks: vec![Hunk {
                    old_start: 1,
                    old_lines: 1,
                    new_start: 1,
                    new_lines: 1,
                    lines: vec!["-b".to_owned(), "+c".to_owned()],
                }],
            }],
        })];
        msg
    }

    fn with_unknown_block() -> Message {
        let mut msg = sample_message();
        msg.content.push(Content::Unknown(UnknownBlock {
            kind: "Undone".to_owned(),
            value: Some(serde_json::json!(["u1"])),
        }));
        msg
    }

    #[rstest]
    #[tokio::test]
    async fn push_then_read_back_one_message() {
        let TestStore {
            store,
            session_store: s,
            ..
        } = make_store().await;
        let msg = sample_message();
        let pushed = s.push(msg.clone()).await.unwrap();

        assert_eq!(pushed.record_id, msg.id);
        assert_eq!(pushed.idx, 0);
        assert_eq!(pushed.appended, Appended::New);
        assert!(pushed.started);
        assert!(s.holds(msg.id).await.unwrap());

        let series = RecordSeriesKey::new(s.host_id(), RecordTag::AiSession);
        let meta = store.first_meta(&series).await.unwrap().unwrap();
        assert_eq!(meta.id, msg.id);
        assert_eq!(meta.idx, 0);

        let loaded = s.load(&[msg.id]).await.unwrap();
        let expected = Message {
            host: Some(s.host_id()),
            ..msg
        };
        assert_eq!(loaded, vec![(expected.id, Loaded::Message(Box::new(expected)))]);
    }

    #[rstest]
    #[case::small_batch(3)]
    #[case::parallel_batch(70)]
    #[tokio::test]
    async fn push_all_stores_batch_in_order(#[case] count: i64) {
        let TestStore {
            db,
            session_store: s,
            ..
        } = make_store().await;
        let handle = sample_handle();
        let msgs: Vec<Message> =
            (0..count).map(|i| message_in(&handle, i, &format!("batch message {i}"))).collect();

        let pushed = s.push_all(msgs.clone()).await.unwrap();
        assert_eq!(pushed.records.len(), msgs.len());
        for (index, (record, msg)) in pushed.records.iter().zip(&msgs).enumerate() {
            assert_eq!(record.idx, index as u64);
            assert_eq!(record.record_id, msg.id);
            assert_eq!(record.appended, Appended::New);
            assert_eq!(record.started, index == 0);
        }

        let session = db.get_session(&handle).await.unwrap().unwrap();
        assert_eq!(session.message_count, count.cast_unsigned());
    }

    #[rstest]
    fn record_body_roundtrips() {
        proptest!(|(m in arb_message())| {
            let bytes = AiSessionRecord::Message(m.clone()).serialize();
            let AiSessionRecord::Message(back) =
                AiSessionRecord::deserialize(&bytes, &AiSessionRecord::VERSION).unwrap();
            prop_assert_eq!(m, back);
        });
    }

    #[rstest]
    #[tokio::test]
    async fn a_patch_round_trips() {
        let TestStore {
            session_store: s, ..
        } = make_store().await;
        let msg = with_patch();
        s.push(msg.clone()).await.unwrap();

        let loaded = s.load(&[msg.id]).await.unwrap();
        let expected = Message {
            host: Some(s.host_id()),
            ..msg
        };
        assert_eq!(loaded, vec![(expected.id, Loaded::Message(Box::new(expected.clone())))]);

        let version = AiSessionRecord::Message(expected.clone()).version();
        let bytes = AiSessionRecord::Message(expected.clone()).serialize_for_version(&version);
        let AiSessionRecord::Message(decoded) =
            AiSessionRecord::deserialize(&bytes, &version).unwrap();
        assert_eq!(
            Message {
                host: Some(s.host_id()),
                ..decoded
            },
            expected
        );
    }

    #[rstest]
    #[tokio::test]
    async fn a_message_with_an_unknown_block_is_kept_whole() {
        let TestStore {
            store,
            db,
            session_store: s,
        } = make_store().await;
        let msg = with_unknown_block();
        s.push(msg.clone()).await.unwrap();

        let series = RecordSeriesKey::new(s.host_id(), RecordTag::AiSession);
        let meta = store.first_meta(&series).await.unwrap().unwrap();
        assert_eq!(meta.version, RecordVersion::V6);

        let projected: Vec<_> = db.messages(&msg.session).try_collect().await.unwrap();
        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].content, msg.content);

        let loaded = s.load(&[msg.id]).await.unwrap();
        assert_eq!(loaded, vec![(msg.id, Loaded::Held)]);
    }

    #[rstest]
    #[tokio::test]
    async fn load_sorts_records_into_message_missing_held_and_skipped() {
        let TestStore {
            store,
            db,
            session_store: s,
        } = make_store().await;
        let handle = sample_handle();
        let host_id = s.host_id();

        let readable = message_in(&handle, 0, "decoded text");
        s.push(readable.clone()).await.unwrap();

        let wrong_key_id = RecordId(atuin_common::utils::uuid_v7());
        let unknown_version_id = RecordId(atuin_common::utils::uuid_v7());
        let corrupt_id = RecordId(atuin_common::utils::uuid_v7());
        let log_only_id = RecordId(atuin_common::utils::uuid_v7());
        let history_wrong_key_id = RecordId(atuin_common::utils::uuid_v7());

        db.apply_synced_page(vec![
            SyncedThreadEntry::Skipped(SkippedRecord {
                id: wrong_key_id,
                idx: 1,
                host: host_id,
                tag: RecordTag::AiSession,
                timestamp: 1,
                version: RecordVersion::V2,
                reason: SkipReason::WrongKey,
            }),
            SyncedThreadEntry::Skipped(SkippedRecord {
                id: unknown_version_id,
                idx: 2,
                host: host_id,
                tag: RecordTag::AiSession,
                timestamp: 2,
                version: RecordVersion::Other("v7".to_owned()),
                reason: SkipReason::UnknownVersion,
            }),
            SyncedThreadEntry::Skipped(SkippedRecord {
                id: corrupt_id,
                idx: 3,
                host: host_id,
                tag: RecordTag::AiSession,
                timestamp: 3,
                version: RecordVersion::V2,
                reason: SkipReason::Corrupt,
            }),
            SyncedThreadEntry::LogOnly(RecordMeta {
                id: log_only_id,
                idx: 4,
                host: host_id,
                tag: RecordTag::AiSession,
                timestamp: 4,
                version: RecordVersion::V0,
            }),
        ])
        .await
        .unwrap();

        let history_skipped = SkippedRecord {
            id: history_wrong_key_id,
            idx: 0,
            host: host_id,
            tag: RecordTag::History,
            timestamp: 5,
            version: RecordVersion::V2,
            reason: SkipReason::WrongKey,
        };
        store.push_skipped([&history_skipped]).await.unwrap();

        let missing = RecordId(atuin_common::utils::uuid_v7());

        let loaded = s
            .load(&[
                wrong_key_id,
                missing,
                readable.id,
                corrupt_id,
                unknown_version_id,
                log_only_id,
                history_wrong_key_id,
            ])
            .await
            .unwrap();

        let expected_readable = Message {
            host: Some(host_id),
            ..readable
        };
        assert_eq!(loaded, [
            (wrong_key_id, Loaded::Held),
            (missing, Loaded::Missing),
            (expected_readable.id, Loaded::Message(Box::new(expected_readable))),
            (corrupt_id, Loaded::Skipped),
            (unknown_version_id, Loaded::Held),
            (log_only_id, Loaded::Skipped),
            (history_wrong_key_id, Loaded::Skipped),
        ]);

        let history_series = RecordSeriesKey::new(host_id, RecordTag::History);
        let history_page = s.page(&history_series, 0..10, 10).await.unwrap();
        assert_eq!(history_page, vec![(0, history_wrong_key_id, Loaded::Skipped)]);
    }

    /// A legacy thread row that isn't migrated yet reads as held, even if the key that encrypted
    /// the row is at hand.
    #[rstest]
    #[tokio::test]
    async fn a_pending_thread_row_reads_as_held() {
        let TestStore {
            store,
            session_store: s,
            ..
        } = make_store().await;
        let host_id = s.host_id();
        let msg = message_in(&sample_handle(), 0, "legacy");
        let legacy = encrypted_record(
            msg.id,
            host_id,
            0,
            RecordVersion::V2,
            AiSessionRecord::Message(msg).serialize_for_version(&RecordVersion::V2),
            &key(),
        );
        store.push_legacy_record(&legacy).await.unwrap();

        assert_eq!(s.load(&[legacy.id]).await.unwrap(), vec![(legacy.id, Loaded::Held)]);
        let series = RecordSeriesKey::new(host_id, RecordTag::AiSession);
        assert_eq!(s.page(&series, 0..1, 10).await.unwrap(), vec![(0, legacy.id, Loaded::Held)]);
    }

    #[rstest]
    #[tokio::test]
    async fn page_stops_at_the_end_of_its_range() {
        let TestStore {
            session_store: s, ..
        } = make_store().await;
        let msgs: Vec<_> = (0..5).map(|i| message_in(&sample_handle(), i, "text")).collect();
        for msg in &msgs {
            s.push(msg.clone()).await.unwrap();
        }
        let series = RecordSeriesKey::new(s.host_id(), RecordTag::AiSession);

        let page = s.page(&series, 1..3, 10).await.unwrap();

        let read: Vec<_> = page.into_iter().map(|(idx, id, _)| (idx, id)).collect();
        assert_eq!(read, [(1, msgs[1].id), (2, msgs[2].id)]);
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum KindRecognition {
        Known,
        Unknown,
    }

    #[rstest]
    #[case(0, KindRecognition::Known)]
    #[case(1, KindRecognition::Unknown)]
    #[case(u8::MAX, KindRecognition::Unknown)]
    fn ai_session_record_is_known_kind_matches_message_kind(
        #[case] kind: u8,
        #[case] expected: KindRecognition,
    ) {
        let actual = if AiSessionRecord::is_known_kind(kind) {
            KindRecognition::Known
        } else {
            KindRecognition::Unknown
        };
        assert_eq!(actual, expected);
    }

    #[derive(Debug, Clone, Copy)]
    enum DecodeSyncedCase {
        ValidV1,
        ValidV2,
        ValidV3,
        ValidV4,
        ValidV5,
        ValidV6,
        WrongKey,
        MalformedCek,
        TamperedCiphertext,
        BadMsgpack,
        BadZstd,
        EmptyPayload,
        UnknownVersionV7,
        UnknownKindByte,
        UnknownHarnessOnSession,
        UnknownHarnessOnParent,
        UnknownContentBlock,
        UnknownVariant(UnknownVariant),
        RetiredV0,
        ApiRequestBlob,
        /// A parentless synthetic-id row that Atuin wrote into a transcript, which has a `cwd`.
        WrittenSyntheticRow,
    }

    /// A field of an enum type in a message, holding a variant that a newer build added.
    #[derive(Debug, Clone, Copy)]
    enum UnknownVariant {
        ParentKind,
        TitleSource,
        TitleChangeSource,
        Role,
        StopReason,
        PatchChange,
    }

    /// A message, and the name of a variant in it that a newer build's record holds instead.
    struct Renamed {
        msg: Message,
        known: &'static str,
        newer: &'static str,
    }

    impl UnknownVariant {
        /// A message whose field holds a known variant, with the name that replaces it.
        fn renamed(self) -> Renamed {
            let mut msg = sample_message();
            let (known, newer) = match self {
                Self::ParentKind => {
                    msg.parent = Some(session_named("parent"));
                    msg.parent_kind = Some(ParentKind::Fork);
                    ("Fork", "Handoff")
                }
                Self::TitleSource => {
                    msg.session_title = Some("named".to_owned());
                    msg.session_title_source = Some(TitleSource::Named);
                    ("Named", "Pinned")
                }
                Self::TitleChangeSource => {
                    msg.title_change = Some(TitleChange::new(TitleSource::Agent, "agent"));
                    ("Agent", "Pinned")
                }
                Self::Role => ("User", "Developer"),
                Self::StopReason => {
                    msg.stop_reason = Some(StopReason::EndTurn);
                    ("EndTurn", "Paused")
                }
                Self::PatchChange => {
                    msg = with_patch();
                    ("Update", "Rename")
                }
            };
            Renamed { msg, known, newer }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ExpectedSyncedRoute {
        Message,
        LogOnly,
        Skipped(SkipReason),
    }

    #[rstest]
    #[case::valid_v1(DecodeSyncedCase::ValidV1, ExpectedSyncedRoute::Message)]
    #[case::valid_v2(DecodeSyncedCase::ValidV2, ExpectedSyncedRoute::Message)]
    #[case::valid_v3(DecodeSyncedCase::ValidV3, ExpectedSyncedRoute::Message)]
    #[case::valid_v4(DecodeSyncedCase::ValidV4, ExpectedSyncedRoute::Message)]
    #[case::valid_v5(DecodeSyncedCase::ValidV5, ExpectedSyncedRoute::Message)]
    #[case::valid_v6(DecodeSyncedCase::ValidV6, ExpectedSyncedRoute::Message)]
    #[case::wrong_key(
        DecodeSyncedCase::WrongKey,
        ExpectedSyncedRoute::Skipped(SkipReason::WrongKey)
    )]
    #[case::malformed_cek(
        DecodeSyncedCase::MalformedCek,
        ExpectedSyncedRoute::Skipped(SkipReason::Corrupt)
    )]
    #[case::tampered_ciphertext(
        DecodeSyncedCase::TamperedCiphertext,
        ExpectedSyncedRoute::Skipped(SkipReason::Corrupt)
    )]
    #[case::bad_msgpack(
        DecodeSyncedCase::BadMsgpack,
        ExpectedSyncedRoute::Skipped(SkipReason::Corrupt)
    )]
    #[case::bad_zstd(DecodeSyncedCase::BadZstd, ExpectedSyncedRoute::Skipped(SkipReason::Corrupt))]
    #[case::empty_payload(
        DecodeSyncedCase::EmptyPayload,
        ExpectedSyncedRoute::Skipped(SkipReason::Corrupt)
    )]
    #[case::unknown_version_v7(
        DecodeSyncedCase::UnknownVersionV7,
        ExpectedSyncedRoute::Skipped(SkipReason::UnknownVersion)
    )]
    #[case::unknown_kind_byte(
        DecodeSyncedCase::UnknownKindByte,
        ExpectedSyncedRoute::Skipped(SkipReason::UnknownVersion)
    )]
    #[case::unknown_harness_on_session(
        DecodeSyncedCase::UnknownHarnessOnSession,
        ExpectedSyncedRoute::Skipped(SkipReason::UnknownVersion)
    )]
    #[case::unknown_harness_on_parent(
        DecodeSyncedCase::UnknownHarnessOnParent,
        ExpectedSyncedRoute::Skipped(SkipReason::UnknownVersion)
    )]
    #[case::unknown_content_block(
        DecodeSyncedCase::UnknownContentBlock,
        ExpectedSyncedRoute::Skipped(SkipReason::UnknownVersion)
    )]
    #[case::unknown_parent_kind(
        DecodeSyncedCase::UnknownVariant(UnknownVariant::ParentKind),
        ExpectedSyncedRoute::Skipped(SkipReason::UnknownVersion)
    )]
    #[case::unknown_title_source(
        DecodeSyncedCase::UnknownVariant(UnknownVariant::TitleSource),
        ExpectedSyncedRoute::Skipped(SkipReason::UnknownVersion)
    )]
    #[case::unknown_title_change_source(
        DecodeSyncedCase::UnknownVariant(UnknownVariant::TitleChangeSource),
        ExpectedSyncedRoute::Skipped(SkipReason::UnknownVersion)
    )]
    #[case::unknown_role(
        DecodeSyncedCase::UnknownVariant(UnknownVariant::Role),
        ExpectedSyncedRoute::Skipped(SkipReason::UnknownVersion)
    )]
    #[case::unknown_stop_reason(
        DecodeSyncedCase::UnknownVariant(UnknownVariant::StopReason),
        ExpectedSyncedRoute::Skipped(SkipReason::UnknownVersion)
    )]
    #[case::unknown_patch_change(
        DecodeSyncedCase::UnknownVariant(UnknownVariant::PatchChange),
        ExpectedSyncedRoute::Skipped(SkipReason::UnknownVersion)
    )]
    #[case::retired_v0(DecodeSyncedCase::RetiredV0, ExpectedSyncedRoute::LogOnly)]
    #[case::api_request_blob(DecodeSyncedCase::ApiRequestBlob, ExpectedSyncedRoute::LogOnly)]
    #[case::written_synthetic_row(
        DecodeSyncedCase::WrittenSyntheticRow,
        ExpectedSyncedRoute::Message
    )]
    fn decode_synced_record_routes_each_case(
        #[case] case: DecodeSyncedCase,
        #[case] expected: ExpectedSyncedRoute,
    ) {
        let active_key = key();
        let other_key = Key::from([0x55u8; 32]);
        let host_id = hid();

        let record = match case {
            DecodeSyncedCase::ValidV1 => {
                let msg = sample_message();
                let payload =
                    AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V1);
                encrypted_record(msg.id, host_id, 0, RecordVersion::V1, payload, &active_key)
            }
            DecodeSyncedCase::ValidV2 => {
                let msg = sample_message();
                let payload =
                    AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V2);
                encrypted_record(msg.id, host_id, 0, RecordVersion::V2, payload, &active_key)
            }
            DecodeSyncedCase::ValidV3 => {
                let mut msg = sample_message();
                msg.provider = Some("openai-codex".to_owned());
                let payload =
                    AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V3);
                encrypted_record(msg.id, host_id, 0, RecordVersion::V3, payload, &active_key)
            }
            DecodeSyncedCase::ValidV4 => {
                let mut msg = sample_message();
                msg.session.harness = HarnessKind::Grok;
                let payload =
                    AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V4);
                encrypted_record(msg.id, host_id, 0, RecordVersion::V4, payload, &active_key)
            }
            DecodeSyncedCase::ValidV5 => {
                let mut msg = sample_message();
                msg.session.harness = HarnessKind::Amp;
                let payload =
                    AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V5);
                encrypted_record(msg.id, host_id, 0, RecordVersion::V5, payload, &active_key)
            }
            DecodeSyncedCase::ValidV6 => {
                let msg = sample_message();
                let payload =
                    AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V6);
                encrypted_record(msg.id, host_id, 0, RecordVersion::V6, payload, &active_key)
            }
            DecodeSyncedCase::WrongKey => {
                let msg = sample_message();
                let payload =
                    AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V2);
                encrypted_record(msg.id, host_id, 0, RecordVersion::V2, payload, &other_key)
            }
            DecodeSyncedCase::MalformedCek => {
                let msg = sample_message();
                let payload =
                    AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V2);
                let mut rec =
                    encrypted_record(msg.id, host_id, 0, RecordVersion::V2, payload, &active_key);
                rec.data.cek = "not json".to_owned();
                rec
            }
            DecodeSyncedCase::TamperedCiphertext => {
                let msg = sample_message();
                let payload =
                    AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V2);
                let mut rec =
                    encrypted_record(msg.id, host_id, 0, RecordVersion::V2, payload, &active_key);
                let mut raw_bytes = rec.data.raw.into_bytes();
                let target = raw_bytes.len() - 4;
                raw_bytes[target] = if raw_bytes[target] == b'A' {
                    b'B'
                } else {
                    b'A'
                };
                rec.data.raw = String::from_utf8(raw_bytes).unwrap();
                rec
            }
            DecodeSyncedCase::BadMsgpack => encrypted_record(
                RecordId(atuin_common::utils::uuid_v7()),
                host_id,
                0,
                RecordVersion::V1,
                vec![0, 0xc1],
                &active_key,
            ),
            DecodeSyncedCase::BadZstd => encrypted_record(
                RecordId(atuin_common::utils::uuid_v7()),
                host_id,
                0,
                RecordVersion::V2,
                vec![0, 0x01, 0x02, 0x03],
                &active_key,
            ),
            DecodeSyncedCase::EmptyPayload => encrypted_record(
                RecordId(atuin_common::utils::uuid_v7()),
                host_id,
                0,
                RecordVersion::V2,
                Vec::new(),
                &active_key,
            ),
            DecodeSyncedCase::UnknownVersionV7 => {
                let msg = sample_message();
                let payload = AiSessionRecord::Message(msg.clone()).serialize();
                encrypted_record(
                    msg.id,
                    host_id,
                    0,
                    RecordVersion::Other("v7".to_owned()),
                    payload,
                    &active_key,
                )
            }
            DecodeSyncedCase::UnknownKindByte => encrypted_record(
                RecordId(atuin_common::utils::uuid_v7()),
                host_id,
                0,
                RecordVersion::V2,
                vec![99, 1, 2, 3],
                &active_key,
            ),
            DecodeSyncedCase::UnknownHarnessOnSession => {
                unknown_harness_record(host_id, &active_key)
            }
            DecodeSyncedCase::UnknownHarnessOnParent => {
                let mut msg = sample_message();
                msg.parent = Some(HarnessSession {
                    harness: HarnessKind::Amp,
                    session: NativeSessionId::from("parent".to_owned()),
                });
                let body =
                    replace_msgpack_str(&rmp_serde::to_vec(&msg).unwrap(), "Amp", "FutureAgent");
                let mut payload = vec![0];
                payload.extend(zstd::bulk::compress(&body, 3).unwrap());
                encrypted_record(msg.id, host_id, 0, RecordVersion::V5, payload, &active_key)
            }
            DecodeSyncedCase::UnknownContentBlock => {
                let msg = with_unknown_block();
                let payload =
                    AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V6);
                encrypted_record(msg.id, host_id, 0, RecordVersion::V6, payload, &active_key)
            }
            DecodeSyncedCase::UnknownVariant(field) => {
                let Renamed { msg, known, newer } = field.renamed();
                let body = replace_msgpack_str(&rmp_serde::to_vec(&msg).unwrap(), known, newer);
                let mut payload = vec![0];
                payload.extend(zstd::bulk::compress(&body, 3).unwrap());
                encrypted_record(msg.id, host_id, 0, RecordVersion::V6, payload, &active_key)
            }
            DecodeSyncedCase::RetiredV0 => encrypted_record(
                RecordId(atuin_common::utils::uuid_v7()),
                host_id,
                0,
                RecordVersion::V0,
                vec![9, 9, 9],
                &active_key,
            ),
            DecodeSyncedCase::ApiRequestBlob | DecodeSyncedCase::WrittenSyntheticRow => {
                let mut msg = sample_message();
                msg.session.harness = HarnessKind::ClaudeCode;
                msg.source_id = SourceId::from("syn-00000000000000b1".to_owned());
                msg.parent_source_id = None;
                msg.role = Role::User;
                if matches!(case, DecodeSyncedCase::WrittenSyntheticRow) {
                    msg.cwd = Some("/work".into());
                }
                let payload =
                    AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V2);
                encrypted_record(msg.id, host_id, 0, RecordVersion::V2, payload, &active_key)
            }
        };

        let expected_id = record.id;
        let entry =
            AiSessionRecord::decode_synced_record(record, &DecryptionKey::new(active_key)).unwrap();
        let actual = match entry {
            SyncedThreadEntry::Message { meta, .. } => {
                assert_eq!(meta.id, expected_id);
                ExpectedSyncedRoute::Message
            }
            SyncedThreadEntry::LogOnly(meta) => {
                assert_eq!(meta.id, expected_id);
                ExpectedSyncedRoute::LogOnly
            }
            SyncedThreadEntry::Skipped(skipped) => {
                assert_eq!(skipped.id, expected_id);
                ExpectedSyncedRoute::Skipped(skipped.reason)
            }
        };
        assert_eq!(actual, expected);
    }

    fn arb_known_harness() -> impl Strategy<Value = HarnessKind> {
        prop_oneof![
            Just(HarnessKind::ClaudeCode),
            Just(HarnessKind::Codex),
            Just(HarnessKind::Copilot),
            Just(HarnessKind::Opencode),
            Just(HarnessKind::Pi),
            Just(HarnessKind::Omp),
            Just(HarnessKind::Grok),
            Just(HarnessKind::Amp),
            Just(HarnessKind::Kiro),
            Just(HarnessKind::Hermes),
            Just(HarnessKind::Vibe),
            Just(HarnessKind::Antigravity),
        ]
    }

    fn arb_harness_session() -> impl Strategy<Value = HarnessSession> {
        (arb_known_harness(), "[a-z0-9_-]{1,10}").prop_map(|(harness, session)| HarnessSession {
            harness,
            session: NativeSessionId::from(session),
        })
    }

    fn arb_short_string() -> impl Strategy<Value = String> {
        "[a-zA-Z0-9 _./:-]{0,16}"
    }

    fn arb_json_leaf() -> impl Strategy<Value = serde_json::Value> {
        prop_oneof![
            Just(serde_json::Value::Null),
            any::<bool>().prop_map(serde_json::Value::Bool),
            (-10_000i64..=10_000i64).prop_map(|n| serde_json::Value::Number(n.into())),
            prop_oneof![Just(0u64), 1u64..10_000, Just(u64::MAX)]
                .prop_map(|n| serde_json::Value::Number(n.into())),
            arb_short_string().prop_map(serde_json::Value::String),
        ]
    }

    fn arb_json_value() -> impl Strategy<Value = serde_json::Value> {
        prop_oneof![
            arb_json_leaf(),
            prop::collection::vec(arb_json_leaf(), 0..=3).prop_map(serde_json::Value::Array),
            prop::collection::btree_map("[a-z]{1,6}", arb_json_leaf(), 0..=3)
                .prop_map(|map| serde_json::Value::Object(map.into_iter().collect())),
        ]
    }

    fn arb_rich_content() -> impl Strategy<Value = Content> {
        let arb_change = prop_oneof![Just(Change::Add), Just(Change::Update), Just(Change::Delete)];
        let arb_hunk = (
            0u64..100,
            0u64..20,
            0u64..100,
            0u64..20,
            prop::collection::vec("[ +-][a-z0-9 ]{0,10}", 0..=3),
        )
            .prop_map(|(old_start, old_lines, new_start, new_lines, lines)| Hunk {
                old_start,
                old_lines,
                new_start,
                new_lines,
                lines,
            });
        let arb_file_patch = (
            "[a-z0-9/._-]{1,12}",
            arb_change,
            prop::option::of("[a-z0-9/._-]{1,12}"),
            prop::collection::vec(arb_hunk, 0..=2),
        )
            .prop_map(|(path, change, moved_to, hunks)| FilePatch {
                path,
                change,
                moved_to,
                hunks,
            });

        prop_oneof![
            prop_oneof![arb_short_string(), Just("compressed-payload-".repeat(20))]
                .prop_map(Content::Text),
            arb_short_string().prop_map(Content::Reasoning),
            ("[a-z0-9_]{1,8}", "[a-z_]{1,8}", arb_json_value()).prop_map(|(id, name, input)| {
                Content::ToolUse(ToolUse {
                    id: ToolCallId::from(id),
                    name,
                    input,
                })
            }),
            ("[a-z0-9_]{1,8}", arb_json_value(), any::<bool>()).prop_map(
                |(call, output, error)| {
                    Content::ToolResult(ToolResult {
                        call: ToolCallId::from(call),
                        output,
                        error,
                    })
                },
            ),
            arb_json_value().prop_map(Content::Other),
            prop::option::of(prop_oneof![Just(0u64), 1u64..50_000, Just(u64::MAX)])
                .prop_map(|tokens| Content::ReasoningSummary { tokens }),
            arb_short_string().prop_map(Content::Summary),
            arb_short_string().prop_map(Content::Error),
            ("[a-z0-9_]{1,8}", prop::collection::vec(arb_file_patch, 0..=2)).prop_map(
                |(call, files)| {
                    Content::Patch(Patch {
                        call: ToolCallId::from(call),
                        files,
                    })
                },
            ),
        ]
    }

    fn arb_timestamp() -> impl Strategy<Value = Timestamp> {
        prop_oneof![
            Just(Message::EARLIEST),
            Just(Message::LATEST),
            Just(Timestamp::UNIX_EPOCH),
            (Message::EARLIEST_SECOND..=Message::LATEST_SECOND, 0i32..1_000_000_000)
                .prop_map(|(sec, nsec)| Timestamp::new(sec, nsec).unwrap()),
        ]
    }

    fn arb_usage() -> impl Strategy<Value = Option<Usage>> {
        let count = prop_oneof![
            Just(None),
            Just(Some(0)),
            (1u64..100_000).prop_map(Some),
            Just(Some(MAX_ROW_TOKENS)),
            Just(Some(MAX_ROW_TOKENS + 1)),
            Just(Some(u64::MAX)),
        ];

        prop_oneof![
            Just(None),
            Just(Some(Usage::default())),
            (count.clone(), count.clone(), count.clone(), count.clone(), count).prop_map(
                |(input, output, cache_read, cache_write, reasoning)| {
                    Some(Usage {
                        input,
                        output,
                        cache_read,
                        cache_write,
                        reasoning,
                    })
                },
            ),
        ]
    }

    fn arb_title_source() -> impl Strategy<Value = TitleSource> {
        prop_oneof![
            Just(TitleSource::Summary),
            Just(TitleSource::Generated),
            Just(TitleSource::Named),
            Just(TitleSource::Agent),
        ]
    }

    fn arb_full_message() -> impl Strategy<Value = Message> {
        let arb_parent_kind = prop_oneof![
            Just(ParentKind::Subagent),
            Just(ParentKind::Fork),
            Just(ParentKind::Continuation),
        ];
        let arb_role = prop_oneof![
            Just(Role::User),
            Just(Role::Assistant),
            Just(Role::System),
            Just(Role::Tool),
            arb_short_string().prop_map(Role::Other),
        ];
        let arb_stop_reason = prop_oneof![
            Just(StopReason::EndTurn),
            Just(StopReason::MaxTokens),
            Just(StopReason::ToolUse),
            Just(StopReason::StopSequence),
            Just(StopReason::Refusal),
            Just(StopReason::Aborted),
            Just(StopReason::Error),
            arb_short_string().prop_map(StopReason::Other),
        ];
        let arb_title_change = (arb_title_source(), prop::option::of(arb_short_string()))
            .prop_map(|(source, text)| TitleChange { source, text });

        (
            (
                arb_harness_session(),
                "src-[a-z0-9]{1,8}",
                prop::option::of(arb_harness_session()),
                prop::option::of(arb_parent_kind),
                prop::option::of("src-[a-z0-9]{1,8}"),
                arb_timestamp(),
                arb_role,
                prop::collection::vec(arb_rich_content(), 0..=4),
            ),
            (
                prop::option::of("/work/[a-z0-9/_-]{0,16}".prop_map(PathBuf::from)),
                prop::option::of(arb_short_string()),
                prop::option::of(arb_short_string()),
                prop::option::of(arb_short_string()),
                arb_usage(),
                prop::option::of(arb_stop_reason),
                prop::option::of(arb_short_string()),
                prop::option::of(arb_title_source()),
                prop::option::of(arb_title_change),
                prop::option::of("[a-z0-9_-]{1,10}"),
                any::<bool>(),
            ),
        )
            .prop_map(
                |(
                    (
                        session,
                        source_id,
                        parent,
                        parent_kind,
                        parent_source_id,
                        timestamp,
                        role,
                        content,
                    ),
                    (
                        cwd,
                        git_branch,
                        model,
                        provider,
                        usage,
                        stop_reason,
                        session_title,
                        session_title_source,
                        title_change,
                        turn_id,
                        has_atuin_id,
                    ),
                )| {
                    Message::builder()
                        .id(RecordId(atuin_common::utils::uuid_v7()))
                        .session(session)
                        .source_id(SourceId::from(source_id))
                        .parent(parent)
                        .parent_kind(parent_kind)
                        .parent_source_id(parent_source_id.map(SourceId::from))
                        .timestamp(timestamp)
                        .role(role)
                        .content(content)
                        .cwd(cwd)
                        .git_branch(git_branch)
                        .model(model)
                        .provider(provider)
                        .usage(usage)
                        .stop_reason(stop_reason)
                        .session_title(session_title)
                        .session_title_source(session_title_source)
                        .title_change(title_change)
                        .turn_id(turn_id)
                        .atuin_id(
                            has_atuin_id
                                .then(|| AtuinSessionId::from(atuin_common::utils::uuid_v7())),
                        )
                        .host(Some(hid()))
                        .build()
                },
            )
    }

    /// Every message round-trips through each record version and `store.db`, as a canonical
    /// copy, as a duplicate that shares the canonical copy's content, and as a duplicate whose
    /// content differs.
    #[rstest]
    fn message_round_trips_losslessly_through_store_db() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        proptest!(ProptestConfig::with_cases(48), |(msg in arb_full_message())| {
            let res: Result<(), TestCaseError> = runtime.block_on(async {
                let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
                let db = AiSessionDatabase::from_store(&store).unwrap();
                let host_a = msg.host.unwrap();
                let host_b = hid();
                let host_c = hid();
                let session_store = AiSessionStore::builder()
                    .store(store.clone())
                    .db(db.clone())
                    .host_id(host_a)
                    .build();

                let versions = [
                    RecordVersion::V1,
                    RecordVersion::V2,
                    RecordVersion::V3,
                    RecordVersion::V4,
                    RecordVersion::V5,
                    RecordVersion::V6,
                ];

                for (slot, version) in versions.into_iter().enumerate() {
                    let mut original = msg.clone();
                    original.id = RecordId(atuin_common::utils::uuid_v7());
                    original.source_id = SourceId::from(format!("{}-{slot}", msg.source_id));
                    original.host = Some(host_a);

                    let encoded =
                        AiSessionRecord::Message(original.clone()).serialize_for_version(&version);
                    let AiSessionRecord::Message(decoded) =
                        AiSessionRecord::deserialize(&encoded, &version).unwrap();
                    prop_assert_eq!(
                        &Message {
                            host: Some(host_a),
                            ..decoded.clone()
                        },
                        &original
                    );

                    let mut dup_original = original.clone();
                    dup_original.id = RecordId(atuin_common::utils::uuid_v7());
                    dup_original.host = Some(host_b);
                    let dup_encoded = AiSessionRecord::Message(dup_original.clone())
                        .serialize_for_version(&version);
                    let AiSessionRecord::Message(dup_decoded) =
                        AiSessionRecord::deserialize(&dup_encoded, &version).unwrap();

                    let mut variant_original = original.clone();
                    variant_original.id = RecordId(atuin_common::utils::uuid_v7());
                    variant_original.host = Some(host_c);
                    variant_original.content.push(Content::Text("only in this copy".to_owned()));
                    let variant_encoded = AiSessionRecord::Message(variant_original.clone())
                        .serialize_for_version(&version);
                    let AiSessionRecord::Message(variant_decoded) =
                        AiSessionRecord::deserialize(&variant_encoded, &version).unwrap();

                    let meta_a = RecordMeta {
                        id: original.id,
                        idx: slot as u64,
                        host: host_a,
                        tag: RecordTag::AiSession,
                        timestamp: 1_700_000_000_000_000_000 + slot as u64,
                        version: version.clone(),
                    };
                    let meta_b = RecordMeta {
                        id: dup_original.id,
                        idx: slot as u64,
                        host: host_b,
                        tag: RecordTag::AiSession,
                        timestamp: 1_700_000_000_000_000_100 + slot as u64,
                        version: version.clone(),
                    };
                    let meta_c = RecordMeta {
                        id: variant_original.id,
                        idx: slot as u64,
                        host: host_c,
                        tag: RecordTag::AiSession,
                        timestamp: 1_700_000_000_000_000_200 + slot as u64,
                        version: version.clone(),
                    };

                    db.apply_synced_page(vec![
                        SyncedThreadEntry::Message {
                            meta: meta_a,
                            prepared: Box::new(PreparedMessage::new(decoded).unwrap()),
                        },
                        SyncedThreadEntry::Message {
                            meta: meta_b,
                            prepared: Box::new(PreparedMessage::new(dup_decoded).unwrap()),
                        },
                        SyncedThreadEntry::Message {
                            meta: meta_c,
                            prepared: Box::new(PreparedMessage::new(variant_decoded).unwrap()),
                        },
                    ])
                    .await
                    .unwrap();

                    let content_ref = async |id: RecordId| -> Option<i64> {
                        atuin_common::db::query_scalar(
                            "SELECT content_ref FROM thread_messages WHERE record_id = ?1",
                        )
                        .bind(id.0.as_bytes().as_slice())
                        .fetch_one(store.sqlite().pool())
                        .await
                        .unwrap()
                    };
                    prop_assert!(content_ref(dup_original.id).await.is_some());
                    prop_assert!(content_ref(variant_original.id).await.is_none());

                    let expected = [&original, &dup_original, &variant_original];
                    let ids = expected.map(|msg| msg.id);
                    let loaded = session_store.load(&ids).await.unwrap();
                    prop_assert_eq!(loaded.len(), expected.len());

                    for (expected_msg, (loaded_id, state)) in expected.into_iter().zip(loaded) {
                        let expected_id = expected_msg.id;
                        prop_assert_eq!(loaded_id, expected_id);
                        let Loaded::Message(loaded_msg) = state else {
                            return Err(TestCaseError::fail(format!(
                                "expected Loaded::Message, got {state:?}"
                            )));
                        };
                        prop_assert_eq!(loaded_msg.as_ref(), expected_msg);

                        let reencoded = AiSessionRecord::Message(*loaded_msg)
                            .serialize_for_version(&version);
                        let AiSessionRecord::Message(redecoded) =
                            AiSessionRecord::deserialize(&reencoded, &version).unwrap();
                        prop_assert_eq!(
                            &Message {
                                host: expected_msg.host,
                                ..redecoded
                            },
                            expected_msg
                        );
                    }
                }

                Ok(())
            });
            res?;
        });
    }

    #[rstest]
    #[tokio::test]
    async fn migrate_legacy_records_transfers_checkpoints_and_decodes_store_rows() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_path = dir.path().join("threads.db");
        let records_path = dir.path().join("store.db");

        let cp_session_a = session_named("cp-a");
        let cp_session_b = HarnessSession {
            harness: HarnessKind::Codex,
            session: NativeSessionId::from("cp-b".to_owned()),
        };
        let cp_a = Checkpoint {
            at: 1024,
            digest: 0x1234_5678,
            generation: 0,
        };
        let cp_b = Checkpoint {
            at: (1 << 63) | 99,
            digest: u64::MAX - 5,
            generation: 0,
        };

        {
            let conn = rusqlite::Connection::open(&legacy_path).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.execute_batch(
                "CREATE TABLE checkpoints (
                    harness INTEGER NOT NULL,
                    session_id TEXT NOT NULL,
                    \"offset\" INTEGER NOT NULL,
                    digest INTEGER NOT NULL,
                    PRIMARY KEY (harness, session_id)
                );",
            )
            .unwrap();
            for (session, cp) in [(&cp_session_a, cp_a), (&cp_session_b, cp_b)] {
                conn.execute(
                    "INSERT INTO checkpoints (harness, session_id, \"offset\", digest) VALUES \
                     (?1, ?2, ?3, ?4)",
                    rusqlite::params![
                        session.harness as i64,
                        session.session.as_ref(),
                        cp.at.cast_signed(),
                        cp.digest.cast_signed(),
                    ],
                )
                .unwrap();
            }
        }
        let store = SqliteStore::new(&records_path, test_local_timeout()).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        let host_id = hid();
        let active_key = key();
        let other_key = Key::from([0x77u8; 32]);
        let session_store =
            AiSessionStore::builder().store(store.clone()).db(db.clone()).host_id(host_id).build();

        let session = session_named("migrated-session");
        let v1_msg = message_in(&session, 1, "legacy alpha message");
        let v2_msg = message_in(&session, 2, "legacy bravo message");
        let mut v3_msg = message_in(&session, 3, "legacy charlie message");
        v3_msg.provider = Some("openai-codex".to_owned());

        let v0_id = RecordId(atuin_common::utils::uuid_v7());
        let mut blob_msg = message_in(&session, 4, "api request blob");
        blob_msg.source_id = SourceId::from("syn-00000000000000b1".to_owned());
        blob_msg.parent_source_id = None;
        blob_msg.role = Role::User;
        let wrong_key_msg = message_in(&session, 5, "wrong key message");
        let v7_msg = message_in(&session, 6, "future v7 message");

        let seed = [
            encrypted_record(
                v1_msg.id,
                host_id,
                0,
                RecordVersion::V1,
                AiSessionRecord::Message(v1_msg.clone()).serialize_for_version(&RecordVersion::V1),
                &active_key,
            ),
            encrypted_record(
                v2_msg.id,
                host_id,
                1,
                RecordVersion::V2,
                AiSessionRecord::Message(v2_msg.clone()).serialize_for_version(&RecordVersion::V2),
                &active_key,
            ),
            encrypted_record(
                v3_msg.id,
                host_id,
                2,
                RecordVersion::V3,
                AiSessionRecord::Message(v3_msg.clone()).serialize_for_version(&RecordVersion::V3),
                &active_key,
            ),
            encrypted_record(v0_id, host_id, 3, RecordVersion::V0, vec![0, 1, 2], &active_key),
            encrypted_record(
                blob_msg.id,
                host_id,
                4,
                RecordVersion::V2,
                AiSessionRecord::Message(blob_msg.clone())
                    .serialize_for_version(&RecordVersion::V2),
                &active_key,
            ),
            encrypted_record(
                wrong_key_msg.id,
                host_id,
                5,
                RecordVersion::V2,
                AiSessionRecord::Message(wrong_key_msg.clone())
                    .serialize_for_version(&RecordVersion::V2),
                &other_key,
            ),
            encrypted_record(
                v7_msg.id,
                host_id,
                6,
                RecordVersion::Other("v7".to_owned()),
                AiSessionRecord::Message(v7_msg.clone()).serialize(),
                &active_key,
            ),
        ];
        for rec in &seed {
            store.push_legacy_record(rec).await.unwrap();
        }

        assert!(session_store.has_legacy_encrypted_records().await.unwrap());

        let progress = LegacyMigrationProgress::default();
        let stats = session_store
            .migrate_legacy_records(
                &active_key,
                std::slice::from_ref(&legacy_path),
                Some(&progress),
            )
            .await
            .unwrap();

        assert_eq!(stats, LegacyMigrationStats {
            migrated: 3,
            skipped: 2,
            log_only: 2,
            checkpoints_copied: 2,
        });
        assert_eq!(progress.snapshot().processed, 7);
        assert!(!session_store.has_legacy_encrypted_records().await.unwrap());

        assert_eq!(db.checkpoint(&cp_session_a).await.unwrap(), Some(cp_a));
        assert_eq!(db.checkpoint(&cp_session_b).await.unwrap(), Some(cp_b));

        let unpacked: i64 = atuin_common::db::query_scalar(
            "SELECT count(*) FROM thread_messages WHERE content_inline IS NOT x''",
        )
        .fetch_one(store.sqlite().pool())
        .await
        .unwrap();
        assert_eq!(unpacked, 0, "the migration packs the messages that it imports");
        assert!(!db.has_pending_compaction().await.unwrap());
        let stored_session = db.get_session(&session).await.unwrap().unwrap();
        assert_eq!(stored_session.message_count, 3);
        let rows: Vec<_> = db.messages(&session).try_collect().await.unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].provider.as_deref(), Some("openai-codex"));

        for term in ["alpha", "bravo", "charlie"] {
            let hits: Vec<_> = db
                .search(SearchTerms::All(vec![term.to_owned()]), &SessionFilter::default(), 0)
                .try_collect()
                .await
                .unwrap();
            assert_eq!(hits.len(), 1, "expected FTS hit for {term}");
        }

        let cleared_unskipped = StoreRowState {
            has_legacy_payload: false,
            skipped: None,
        };
        for id in [v1_msg.id, v2_msg.id, v3_msg.id, v0_id, blob_msg.id] {
            assert_eq!(inspect_store_row(&store, id).await, cleared_unskipped);
        }
        assert_eq!(inspect_store_row(&store, wrong_key_msg.id).await, StoreRowState {
            has_legacy_payload: false,
            skipped: Some("wrong_key".to_owned()),
        });
        assert_eq!(inspect_store_row(&store, v7_msg.id).await, StoreRowState {
            has_legacy_payload: false,
            skipped: Some("unknown_version".to_owned()),
        });

        assert!(!legacy_path.exists());
        assert!(in_legacy(&legacy_path).exists());
        assert!(
            session_store.store.legacy_database_imported(LegacyDatabase::Threads).await.unwrap()
        );

        let second = session_store.migrate_legacy_records(&active_key, &[], None).await.unwrap();
        assert_eq!(second, LegacyMigrationStats::default());
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PayloadFraming {
        Uncompressed,
        Zstd,
    }

    #[rstest]
    #[case::v1(RecordVersion::V1, PayloadFraming::Uncompressed)]
    #[case::v2(RecordVersion::V2, PayloadFraming::Zstd)]
    #[case::v3(RecordVersion::V3, PayloadFraming::Zstd)]
    #[case::v4(RecordVersion::V4, PayloadFraming::Zstd)]
    #[case::v5(RecordVersion::V5, PayloadFraming::Zstd)]
    #[case::v6(RecordVersion::V6, PayloadFraming::Zstd)]
    fn serialize_for_version_matches_expected_compression_framing(
        #[case] version: RecordVersion,
        #[case] expected_framing: PayloadFraming,
    ) {
        const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];

        let msg = sample_message();
        let bytes = AiSessionRecord::Message(msg.clone()).serialize_for_version(&version);
        assert_eq!(bytes[0], 0);
        let actual_framing = if bytes[1..5] == ZSTD_MAGIC {
            PayloadFraming::Zstd
        } else {
            PayloadFraming::Uncompressed
        };
        assert_eq!(actual_framing, expected_framing);

        let AiSessionRecord::Message(decoded) =
            AiSessionRecord::deserialize(&bytes, &version).unwrap();
        assert_eq!(decoded, msg);
    }

    #[rstest]
    #[tokio::test]
    async fn page_returns_decoded_held_and_skipped_rows() {
        let TestStore {
            db,
            session_store: s,
            ..
        } = make_store().await;
        let handle = sample_handle();
        let host_id = s.host_id();
        let series = RecordSeriesKey::new(host_id, RecordTag::AiSession);

        let decoded_msg = message_in(&handle, 0, "decoded");
        s.push(decoded_msg.clone()).await.unwrap();

        let held_id = RecordId(atuin_common::utils::uuid_v7());
        let corrupt_id = RecordId(atuin_common::utils::uuid_v7());
        let log_only_id = RecordId(atuin_common::utils::uuid_v7());
        db.apply_synced_page(vec![
            SyncedThreadEntry::Skipped(SkippedRecord {
                id: held_id,
                idx: 1,
                host: host_id,
                tag: RecordTag::AiSession,
                timestamp: 1,
                version: RecordVersion::V2,
                reason: SkipReason::WrongKey,
            }),
            SyncedThreadEntry::Skipped(SkippedRecord {
                id: corrupt_id,
                idx: 2,
                host: host_id,
                tag: RecordTag::AiSession,
                timestamp: 2,
                version: RecordVersion::V2,
                reason: SkipReason::Corrupt,
            }),
            SyncedThreadEntry::LogOnly(RecordMeta {
                id: log_only_id,
                idx: 3,
                host: host_id,
                tag: RecordTag::AiSession,
                timestamp: 3,
                version: RecordVersion::V0,
            }),
        ])
        .await
        .unwrap();

        let page = s.page(&series, 0..10, 10).await.unwrap();
        let expected_decoded = Message {
            host: Some(host_id),
            ..decoded_msg
        };
        assert_eq!(page, vec![
            (0, expected_decoded.id, Loaded::Message(Box::new(expected_decoded))),
            (1, held_id, Loaded::Held),
            (2, corrupt_id, Loaded::Skipped),
            (3, log_only_id, Loaded::Skipped),
        ]);
    }

    /// Stores `checkpoint` for `session` in a legacy sidecar at `path`, creating the file and
    /// its `checkpoints` table if needed.
    fn write_legacy_checkpoint(
        path: &std::path::Path,
        session: &HarnessSession,
        checkpoint: Checkpoint,
    ) {
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS checkpoints (
                harness INTEGER NOT NULL,
                session_id TEXT NOT NULL,
                \"offset\" INTEGER NOT NULL,
                digest INTEGER NOT NULL,
                PRIMARY KEY (harness, session_id)
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO checkpoints (harness, session_id, \"offset\", digest) VALUES (?1, ?2, \
             ?3, ?4)",
            rusqlite::params![
                session.harness as i64,
                session.session.as_ref(),
                checkpoint.at.cast_signed(),
                checkpoint.digest.cast_signed(),
            ],
        )
        .unwrap();
    }

    /// Creates a legacy sidecar at `path` whose message content smolqlite packed, like the
    /// `threads-smolqlite.db` that the `atuin config enable smolqlite` of earlier versions created.
    fn write_packed_sidecar(path: &std::path::Path) {
        smolqlite::register().unwrap();
        let conn = rusqlite::Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (
                seq INTEGER PRIMARY KEY,
                session INTEGER NOT NULL,
                content TEXT NOT NULL
            );",
        )
        .unwrap();
        let select = |sql: &str| conn.query_row(sql, [], |_| Ok(())).unwrap();
        select(
            r#"SELECT smolqlite_column('messages', 'content', '{
                "group": "session",
                "order": "seq",
                "tiers": [{"idle_time_ms": 3600000, "chunk_size_bytes": 262144, "level": 3}]
            }')"#,
        );
        conn.execute_batch(
            "INSERT INTO messages (session, content_inline) VALUES (1, 'a reply');
             INSERT INTO _smolqlite_1_checkpoints (time_ms, counter) VALUES (0, 1);",
        )
        .unwrap();
        select("SELECT smolqlite_service(1000)");
        let chunks: i64 = conn
            .query_row("SELECT count(*) FROM _smolqlite_1_chunks", [], |row| row.get(0))
            .unwrap();
        assert_eq!(chunks, 1, "the sidecar holds packed content");
    }

    /// The sidecar whose content smolqlite packed is migrated and moved into `legacy/` like the
    /// others.
    #[rstest]
    #[tokio::test]
    async fn migrate_legacy_records_copies_the_checkpoints_of_a_packed_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let TestStore {
            session_store, db, ..
        } = make_store().await;
        let packed = dir.path().join("threads-smolqlite.db");
        let session = session_named("packed");
        let checkpoint = Checkpoint {
            at: 300,
            digest: 600,
            generation: 0,
        };
        write_packed_sidecar(&packed);
        write_legacy_checkpoint(&packed, &session, checkpoint);

        let stats = session_store
            .migrate_legacy_records(&key(), std::slice::from_ref(&packed), None)
            .await
            .unwrap();

        assert_eq!(stats.checkpoints_copied, 1);
        assert_eq!(db.checkpoint(&session).await.unwrap(), Some(checkpoint));
        assert!(!packed.exists());
        assert!(in_legacy(&packed).exists());
    }

    /// Both legacy sidecars are migrated and moved into `legacy/` in one pass, and the first one's
    /// checkpoint wins for a session that both hold.
    #[rstest]
    #[tokio::test]
    async fn migrate_legacy_records_copies_and_moves_every_legacy_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let TestStore {
            session_store, db, ..
        } = make_store().await;
        let newer = dir.path().join("threads.db");
        let older = dir.path().join("ai_session_sidecar.db");
        let shared = session_named("shared");
        let only_older = session_named("only-older");
        let checkpoint = |at| Checkpoint {
            at,
            digest: at * 2,
            generation: 0,
        };
        write_legacy_checkpoint(&newer, &shared, checkpoint(300));
        write_legacy_checkpoint(&older, &shared, checkpoint(100));
        write_legacy_checkpoint(&older, &only_older, checkpoint(200));

        let stats = session_store
            .migrate_legacy_records(&key(), &[newer.clone(), older.clone()], None)
            .await;

        assert_eq!(stats.unwrap().checkpoints_copied, 2);
        assert_eq!(db.checkpoint(&shared).await.unwrap(), Some(checkpoint(300)));
        assert_eq!(db.checkpoint(&only_older).await.unwrap(), Some(checkpoint(200)));
        for sidecar in [&newer, &older] {
            assert!(!sidecar.exists());
            assert!(in_legacy(sidecar).exists());
        }
        assert!(
            session_store.store.legacy_database_imported(LegacyDatabase::Threads).await.unwrap()
        );
    }

    #[rstest]
    #[tokio::test]
    async fn copy_checkpoints_preserves_existing_and_handles_missing_table() {
        let dir = tempfile::tempdir().unwrap();
        let TestStore { db, .. } = make_store().await;
        let existing_session = session_named("existing");
        let new_session = session_named("new");

        let keep = Checkpoint {
            at: 500,
            digest: 11,
            generation: 0,
        };
        let older = Checkpoint {
            at: 100,
            digest: 22,
            generation: 0,
        };
        let fresh = Checkpoint {
            at: 200,
            digest: 33,
            generation: 0,
        };
        db.set_checkpoint(&existing_session, keep).await.unwrap();

        let legacy_path = dir.path().join("threads.db");
        {
            let conn = rusqlite::Connection::open(&legacy_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE checkpoints (
                    harness INTEGER NOT NULL,
                    session_id TEXT NOT NULL,
                    \"offset\" INTEGER NOT NULL,
                    digest INTEGER NOT NULL,
                    PRIMARY KEY (harness, session_id)
                );",
            )
            .unwrap();
            for (session, cp) in [(&existing_session, older), (&new_session, fresh)] {
                conn.execute(
                    "INSERT INTO checkpoints (harness, session_id, \"offset\", digest) VALUES \
                     (?1, ?2, ?3, ?4)",
                    rusqlite::params![
                        session.harness as i64,
                        session.session.as_ref(),
                        cp.at.cast_signed(),
                        cp.digest.cast_signed(),
                    ],
                )
                .unwrap();
            }
        }

        let copied = db.copy_checkpoints_from(&legacy_path).await.unwrap();
        assert_eq!(copied, 1);
        assert_eq!(db.checkpoint(&existing_session).await.unwrap(), Some(keep));
        assert_eq!(db.checkpoint(&new_session).await.unwrap(), Some(fresh));

        let empty_legacy = dir.path().join("empty.db");
        drop(rusqlite::Connection::open(&empty_legacy).unwrap());
        assert_eq!(db.copy_checkpoints_from(&empty_legacy).await.unwrap(), 0);
    }

    #[rstest]
    #[tokio::test]
    async fn migrate_legacy_records_marks_malformed_cek_blob_corrupt() {
        let TestStore {
            store,
            session_store: s,
            ..
        } = make_store().await;
        let bad_id = RecordId(atuin_common::utils::uuid_v7());
        let mut tx = store.begin_log_tx().await.unwrap();
        tx.insert(&RecordMeta {
            id: bad_id,
            idx: 0,
            host: s.host_id(),
            tag: RecordTag::AiSession,
            timestamp: 1,
            version: RecordVersion::V2,
        })
        .await
        .unwrap();
        tx.commit().await.unwrap();
        atuin_common::db::query(
            "INSERT INTO legacy_store_payloads (record_id, data, cek) VALUES (?1, X'deadbeef', \
             X'010203')",
        )
        .bind(bad_id.0.as_bytes().as_slice())
        .execute(store.sqlite().pool())
        .await
        .unwrap();

        let stats = s.migrate_legacy_records(&key(), &[], None).await.unwrap();
        assert_eq!(stats, LegacyMigrationStats {
            migrated: 0,
            skipped: 1,
            log_only: 0,
            checkpoints_copied: 0,
        });
        assert!(!s.has_legacy_encrypted_records().await.unwrap());

        assert_eq!(inspect_store_row(&store, bad_id).await, StoreRowState {
            has_legacy_payload: false,
            skipped: Some("corrupt".to_owned()),
        });
    }

    /// A legacy thread record that the migration can't decode becomes a skipped row, and the
    /// migration deletes its ciphertext.
    #[rstest]
    #[tokio::test]
    async fn a_legacy_thread_row_that_cant_be_decoded_loses_its_ciphertext() {
        let TestStore {
            store,
            session_store,
            ..
        } = make_store().await;
        let host_id = session_store.host_id();
        let session = session_named("undecodable-session");
        let decoded = message_in(&session, 0, "decoded message");
        let wrong_key = message_in(&session, 1, "message under another key");
        let corrupt_id = RecordId(atuin_common::utils::uuid_v7());
        let v2_payload = |msg: &Message| {
            AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V2)
        };
        let records = [
            encrypted_record(
                decoded.id,
                host_id,
                0,
                RecordVersion::V2,
                v2_payload(&decoded),
                &key(),
            ),
            encrypted_record(
                wrong_key.id,
                host_id,
                1,
                RecordVersion::V2,
                v2_payload(&wrong_key),
                &Key::from([0x99u8; 32]),
            ),
            encrypted_record(corrupt_id, host_id, 2, RecordVersion::V1, vec![0, 0xc1], &key()),
        ];
        for record in &records {
            store.push_legacy_record(record).await.unwrap();
        }

        let stats = session_store.migrate_legacy_records(&key(), &[], None).await.unwrap();

        assert_eq!(stats, LegacyMigrationStats {
            migrated: 1,
            skipped: 2,
            log_only: 0,
            checkpoints_copied: 0,
        });
        let state = async |id| store.get_raw_store_row(id).await.unwrap().unwrap().state;
        assert_eq!(state(decoded.id).await, StoredState::Decoded(()));
        assert_eq!(state(wrong_key.id).await, StoredState::Skipped(SkipReason::WrongKey));
        assert_eq!(state(corrupt_id).await, StoredState::Skipped(SkipReason::Corrupt));
        let payloads: i64 =
            atuin_common::db::query_scalar("SELECT count(*) FROM legacy_store_payloads")
                .fetch_one(store.sqlite().pool())
                .await
                .unwrap();
        assert_eq!(payloads, 0);
        assert!(!store.has_any_legacy_payloads().await.unwrap());
    }

    #[derive(Debug, Clone, Copy)]
    enum CorruptLegacySidecar {
        GarbageBytes,
        CorruptBtreePage,
    }

    #[rstest]
    #[case::not_a_database(CorruptLegacySidecar::GarbageBytes)]
    #[case::database_corrupt(CorruptLegacySidecar::CorruptBtreePage)]
    #[tokio::test]
    async fn migrate_legacy_records_skips_corrupt_sidecar_and_migrates_records(
        #[case] corruption: CorruptLegacySidecar,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let legacy_path = dir.path().join("threads.db");
        let wal_path = dir.path().join("threads.db-wal");
        let shm_path = dir.path().join("threads.db-shm");
        let records_path = dir.path().join("store.db");

        match corruption {
            CorruptLegacySidecar::GarbageBytes => {
                std::fs::write(&legacy_path, b"not a valid sqlite database file").unwrap();
                let check = rusqlite::Connection::open_with_flags(
                    &legacy_path,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )
                .unwrap();
                let err = check
                    .query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))
                    .expect_err("garbage file must fail with NotADatabase");
                assert_eq!(err.sqlite_error_code(), Some(rusqlite::ErrorCode::NotADatabase));
            }
            CorruptLegacySidecar::CorruptBtreePage => {
                {
                    let conn = rusqlite::Connection::open(&legacy_path).unwrap();
                    conn.execute_batch(
                        "CREATE TABLE checkpoints (
                            harness INTEGER NOT NULL,
                            session_id TEXT NOT NULL,
                            \"offset\" INTEGER NOT NULL,
                            digest INTEGER NOT NULL,
                            PRIMARY KEY (harness, session_id)
                        );
                        INSERT INTO checkpoints (harness, session_id, \"offset\", digest)
                        VALUES (1, 'corrupt-cp', 100, 200);",
                    )
                    .unwrap();
                }
                let mut bytes = std::fs::read(&legacy_path).unwrap();
                let page_size = usize::from(u16::from_be_bytes([bytes[16], bytes[17]]));
                assert!(
                    bytes.len() > page_size,
                    "expected checkpoints table to allocate pages beyond sqlite_master"
                );
                // Overwrite the B-tree page type byte on every page after page 1 so querying
                // `checkpoints` fails with `SQLITE_CORRUPT`.
                for page_start in (page_size..bytes.len()).step_by(page_size) {
                    bytes[page_start] = 0xff;
                }
                std::fs::write(&legacy_path, bytes).unwrap();

                let check = rusqlite::Connection::open_with_flags(
                    &legacy_path,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )
                .unwrap();
                let err = check
                    .query_row(
                        "SELECT harness, session_id, \"offset\", digest FROM checkpoints LIMIT 1",
                        [],
                        |row| row.get::<_, i64>(0),
                    )
                    .expect_err("corrupted checkpoints pages must fail with DatabaseCorrupt");
                assert_eq!(err.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseCorrupt));
            }
        }
        std::fs::write(&wal_path, b"stale wal").unwrap();
        std::fs::write(&shm_path, b"stale shm").unwrap();

        let store = SqliteStore::new(&records_path, test_local_timeout()).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        let host_id = hid();
        let active_key = key();
        let session_store =
            AiSessionStore::builder().store(store.clone()).db(db.clone()).host_id(host_id).build();

        let session = session_named("survives-corrupt-sidecar");
        let msg_a = message_in(&session, 1, "first migrated message");
        let msg_b = message_in(&session, 2, "second migrated message");
        for (idx, msg) in [&msg_a, &msg_b].into_iter().enumerate() {
            let rec = encrypted_record(
                msg.id,
                host_id,
                idx as u64,
                RecordVersion::V2,
                AiSessionRecord::Message(msg.clone()).serialize_for_version(&RecordVersion::V2),
                &active_key,
            );
            store.push_legacy_record(&rec).await.unwrap();
        }

        let stats = session_store
            .migrate_legacy_records(&active_key, std::slice::from_ref(&legacy_path), None)
            .await
            .unwrap();
        assert_eq!(stats, LegacyMigrationStats {
            migrated: 2,
            skipped: 0,
            log_only: 0,
            checkpoints_copied: 0,
        });
        assert!(!session_store.has_legacy_encrypted_records().await.unwrap());
        // A corrupt sidecar moves too, with its `-wal` and `-shm` files.
        for file in [&legacy_path, &wal_path, &shm_path] {
            assert!(!file.exists());
            assert!(in_legacy(file).exists());
        }
        assert!(
            session_store.store.legacy_database_imported(LegacyDatabase::Threads).await.unwrap()
        );

        let stored = db.get_session(&session).await.unwrap().unwrap();
        assert_eq!(stored.message_count, 2);
        let hits: Vec<_> = db
            .search(SearchTerms::All(vec!["migrated".to_owned()]), &SessionFilter::default(), 0)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
    }

    /// A retry deletes the legacy thread rows that the migration skipped under the wrong key, so
    /// that sync downloads their records again.
    #[rstest]
    #[tokio::test]
    async fn legacy_records_skipped_under_wrong_key_are_deleted_and_queued_on_retry() {
        let TestStore {
            store,
            db,
            session_store,
        } = make_store().await;
        let host_id = session_store.host_id();
        let session = session_named("recovered-session");
        let messages: Vec<Message> =
            (0..3).map(|index| message_in(&session, index, "local-only thread")).collect();
        for (idx, message) in (0u64..).zip(&messages) {
            store
                .push_legacy_record(&encrypted_record(
                    message.id,
                    host_id,
                    idx,
                    RecordVersion::V2,
                    AiSessionRecord::Message(message.clone())
                        .serialize_for_version(&RecordVersion::V2),
                    &key(),
                ))
                .await
                .unwrap();
        }

        // The key file held another key at upgrade time, so every legacy row is skipped.
        let other_key = Key::from([0x88u8; 32]);
        let stats = session_store.migrate_legacy_records(&other_key, &[], None).await.unwrap();
        assert_eq!(stats.skipped, 3);
        assert_eq!(db.get_session(&session).await.unwrap(), None);
        for message in &messages {
            assert_eq!(inspect_store_row(&store, message.id).await, StoreRowState {
                has_legacy_payload: false,
                skipped: Some("wrong_key".to_owned()),
            });
        }

        assert_eq!(store.record_key_and_clear_wrong_key(&key().key_id()).await.unwrap(), 3);

        for message in &messages {
            assert!(!store.contains(message.id).await.unwrap());
        }
        assert_eq!(store.retry_series().await.unwrap(), [RecordSeriesKey::new(
            host_id,
            RecordTag::AiSession
        )]);
        assert_eq!(
            session_store.migrate_legacy_records(&key(), &[], None).await.unwrap(),
            LegacyMigrationStats::default()
        );
        assert_eq!(db.get_session(&session).await.unwrap(), None);
    }

    /// A thread store in a file, so that its compaction changes the file.
    struct FileThreadStore {
        records: AiSessionStore,
        _dir: tempfile::TempDir,
    }

    impl FileThreadStore {
        /// Appends a session of messages whose content spills into overflow pages, which packing
        /// frees.
        async fn append_long_session(&self, name: &str) {
            let reply = "a long reply ".repeat(1024);
            let session = session_named(name);
            for i in 0..50 {
                self.records.db.append(&message_in(&session, i, &reply)).await.unwrap();
            }
        }

        /// Leaves a compaction pending, as the upgrade to smolqlite and the import of legacy
        /// threads do.
        async fn leave_compaction_pending(&self) {
            atuin_common::db::query(
                "UPDATE store_meta SET threads_compaction_pending = 1 WHERE id = 0",
            )
            .execute(self.records.store.sqlite().pool())
            .await
            .unwrap();
        }

        async fn count(&self, sql: &'static str) -> i64 {
            atuin_common::db::query_scalar(sql)
                .fetch_one(self.records.store.sqlite().pool())
                .await
                .unwrap()
        }

        async fn unpacked(&self) -> i64 {
            self.count("SELECT count(*) FROM thread_messages WHERE content_inline IS NOT x''").await
        }

        async fn free_pages(&self) -> i64 {
            self.count("PRAGMA freelist_count").await
        }
    }

    #[fixture]
    async fn file_thread_store() -> FileThreadStore {
        let dir = tempfile::tempdir().unwrap();
        let store =
            SqliteStore::new(dir.path().join("store.db"), test_local_timeout()).await.unwrap();
        let db = AiSessionDatabase::from_store(&store).unwrap();
        let records = AiSessionStore::builder().store(store).db(db).host_id(hid()).build();
        FileThreadStore { records, _dir: dir }
    }

    /// A pending compaction follows the packing of every message, including the messages of a
    /// session that is still active. Later maintenance leaves free pages for SQLite to reuse.
    #[rstest]
    #[tokio::test]
    async fn maintenance_compacts_the_store_once_after_packing_every_message(
        #[future(awt)] file_thread_store: FileThreadStore,
    ) {
        let FileThreadStore { records, .. } = &file_thread_store;
        let mut attempt = CompactionAttempt::NotYet;
        // smolqlite hasn't seen any of the messages, so each session counts as active.
        file_thread_store.append_long_session("imported").await;
        file_thread_store.leave_compaction_pending().await;

        records.upkeep(&mut attempt).await.unwrap();
        assert_eq!(file_thread_store.unpacked().await, 0);
        assert_eq!(file_thread_store.free_pages().await, 0, "the compaction follows the packing");
        assert!(!records.db.has_pending_compaction().await.unwrap());

        file_thread_store.append_long_session("later").await;
        records.db.pack_all_messages().await.unwrap();
        records.upkeep(&mut attempt).await.unwrap();
        assert!(file_thread_store.free_pages().await > 0, "maintenance compacts only once");
    }

    /// A migration that stopped after it stored its pages left the compaction pending, so the next
    /// migration packs every message and compacts the store, although it migrates nothing.
    #[rstest]
    #[tokio::test]
    async fn the_next_migration_finishes_the_compaction_of_a_stopped_one(
        #[future(awt)] file_thread_store: FileThreadStore,
    ) {
        let FileThreadStore { records, .. } = &file_thread_store;
        file_thread_store.append_long_session("imported").await;
        file_thread_store.leave_compaction_pending().await;

        let stats = records.migrate_legacy_records(&key(), &[], None).await.unwrap();
        assert_eq!(stats, LegacyMigrationStats::default());
        assert_eq!(file_thread_store.unpacked().await, 0);
        assert_eq!(file_thread_store.free_pages().await, 0);
        assert!(!records.db.has_pending_compaction().await.unwrap());
    }

    /// Once maintenance has tried a compaction, a compaction that is still pending waits until
    /// maintenance starts again.
    #[rstest]
    #[tokio::test]
    async fn a_pending_compaction_waits_for_the_next_start_of_maintenance(
        #[future(awt)] file_thread_store: FileThreadStore,
    ) {
        let FileThreadStore { records, .. } = &file_thread_store;
        file_thread_store.append_long_session("imported").await;
        records.db.pack_all_messages().await.unwrap();
        file_thread_store.leave_compaction_pending().await;

        let mut attempt = CompactionAttempt::Made;
        records.upkeep(&mut attempt).await.unwrap();
        assert!(file_thread_store.free_pages().await > 0);
        assert!(records.db.has_pending_compaction().await.unwrap());

        let mut restarted = CompactionAttempt::NotYet;
        records.upkeep(&mut restarted).await.unwrap();
        assert_eq!(file_thread_store.free_pages().await, 0);
        assert!(!records.db.has_pending_compaction().await.unwrap());
    }
}
