use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use atuin_common::encryption::paseto_v4::{EncryptedData, Key};
use atuin_common::harnesstools::session::synthetic::SYNTHETIC;
use atuin_common::harnesstools::session::{Content, Role};
use atuin_domain::record::{
    DecryptedData, Host, HostId, Record, RecordId, RecordIdx, RecordSeriesKey, RecordTag,
    RecordVersion,
};
use itertools::Itertools as _;
use tracing::{debug, warn};
use typed_builder::TypedBuilder;

use crate::ai_session::database::{
    AiSessionDatabase, ContentFormat, DbError, Generation, NewRow, PreparedMessage, Watermark,
};
use crate::ai_session::{HarnessKind, Message, ThreadDeletion};
use crate::record::decode::{decode_parallel, map_parallel};
use crate::record::sqlite_store::SqliteStore;

/// The zstd level of a v2 record's body: on captured messages, higher levels shrink them only a
/// little more, for several times the time.
const RECORD_ZSTD_LEVEL: i32 = 3;

/// Records read from the record store at a time while reprojecting, each page appended in one
/// transaction: fewer, larger commits flush and merge the search index far less often. A page
/// holds capture off for as long as it takes to append (a fraction of a second).
const REPROJECT_PAGE: u16 = 4096;

/// How many times one reprojection starts over after an invalidation lands in the middle of it.
/// Past that it gives up for now with [`BuildError::Incomplete`]: the invalidation cleared the
/// watermarks it concerned, so the next reprojection replays whatever this one left.
const REPROJECT_PASSES: usize = 4;

#[derive(Debug, Clone, TypedBuilder)]
pub struct AiSessionStore {
    store: SqliteStore,
    host_id: HostId,
    key: Key,
}

/// What capture knows of this host's watermark before it pushes a record, for
/// [`AiSessionStore::advance_past_capture`] to move it past the record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMark {
    /// Nothing but the invalidation generation, read before the push.
    Unknown(Generation),
    /// Where capture last moved it, and the generation it moved it under: no invalidation since
    /// means it still stands there.
    Moved {
        generation: Generation,
        mark: Watermark,
    },
}

#[expect(clippy::large_enum_variant, reason = "nearly every record carries a message")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiSessionRecord {
    Message(Message),
    Delete(ThreadDeletion),
    /// A discarded message's original slot when a store has already removed its payload.
    Erased,
}

#[derive(Debug, thiserror::Error)]
pub enum DecodeError {
    #[error("empty thread record")]
    Empty,
    #[error("unknown thread record kind {0}")]
    UnknownKind(u8),
    #[error("unknown or empty thread deletion target")]
    UnknownDeletion,
    #[error("unknown thread record version {}", .0.as_str())]
    UnknownVersion(RecordVersion),
    /// Only written by builds from before records stored the session's id.
    #[error("thread record version {} is no longer read", .0.as_str())]
    Retired(RecordVersion),
    #[error("failed to decode thread record body: {0}")]
    Body(#[from] rmp_serde::decode::Error),
    #[error("failed to decompress thread record body: {0}")]
    Decompress(#[source] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error("unknown or empty thread deletion target")]
    InvalidDeletion,
    #[error("a thread or message identifier is too large for encrypted sync")]
    DeletionTooLarge,
    #[error(transparent)]
    Store(#[from] eyre::Report),
}

/// Errors returned by [`AiSessionStore::load`] and [`AiSessionStore::page`].
#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error(transparent)]
    Store(#[from] eyre::Report),
}

/// A record [`AiSessionStore::load`] or [`AiSessionStore::page`] read, as the store holds it now.
#[derive(Debug, PartialEq, Eq)]
pub enum Loaded {
    /// Its message, with the host from the record's envelope.
    Message(Box<Message>),
    /// Not stored: its push hasn't happened yet, or failed. Only [`AiSessionStore::load`] reports
    /// it.
    Missing,
    /// Stored, but this build can't read it yet: under another key, or of a kind or version from a
    /// later build. A message that holds a [`Content::Unknown`] block is held too. Octavo keeps
    /// the first copy of a message that it's given, so the message waits for a build that reads
    /// all of it.
    Held,
    /// Stored, and no build will read it: of another tag, retired, undecodable, or an api-request
    /// blob.
    Skipped,
}

#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error(transparent)]
    Store(#[from] eyre::Report),
    #[error(transparent)]
    Db(#[from] DbError),
    /// Invalidations kept landing in the middle of it: after `REPROJECT_PASSES` passes the
    /// sidecar may still be missing records. The next reprojection replays what this one left.
    #[error("the threads projection kept being invalidated, and is incomplete")]
    Incomplete,
    /// Only [`AiSessionStore::reproject_beside_capture`]: the host's series was rewritten or
    /// deleted under its watermark, and forgetting what it projected would delete rows of this
    /// host, which capture dedups against. Nothing was forgotten: the caller must have it
    /// forgotten with capture held off, then replay.
    #[error("the thread records of host {0} were rewritten under capture")]
    ForgetHeldOff(HostId),
}

impl AiSessionRecord {
    const MESSAGE_KIND: u8 = 0;
    const DELETE_KIND: u8 = 1;
    const ERASED_KIND: u8 = 2;

    /// v1: positional msgpack, so any change to [`Message`]'s fields needs a new version. v2:
    /// v1's body, compressed with zstd (captured tool payloads compress about 2.4 times). v0
    /// (named msgpack, without [`Message::atuin_id`]) is no longer read.
    pub const VERSION: RecordVersion = RecordVersion::V2;

    /// The version this record is written as, all with the same body: [`Self::VERSION`], or v3
    /// for a message naming a harness v2 readers don't know (omp), or with a field they don't
    /// ([`Message::provider`]), v4 for one naming a harness v3 readers don't know (Grok), or v5
    /// for one naming a harness v4 readers don't know (Amp, and any added since). Readers skip
    /// what they can't decode for good, and hold a version they don't know until they're
    /// upgraded. v5 readers read a harness they don't know as [`HarnessKind::Unknown`], so later
    /// harnesses need no version of their own.
    ///
    /// A message that holds a block v5 readers don't know is written as v6. v6 readers read a
    /// block that they don't know as [`Content::Unknown`]. So later blocks need no version of
    /// their own either.
    #[must_use]
    pub fn version(&self) -> RecordVersion {
        match self {
            Self::Delete(_) | Self::Erased => Self::VERSION,
            Self::Message(msg) => {
                let harnesses: Vec<_> = std::iter::once(msg.session.harness)
                    .chain(msg.parent.as_ref().map(|p| p.harness))
                    .collect();
                let v4_knows = |h: &HarnessKind| {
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
                // This match names every block kind, so a new kind has to be placed in it. v5
                // readers know no kind added since.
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
                    // A block kept from a newer build's record. v5 readers don't know it either.
                    Content::Unknown(_) => false,
                };
                if !msg.content.iter().all(v5_knows) {
                    RecordVersion::V6
                } else if !harnesses.iter().all(v4_knows) {
                    RecordVersion::V5
                } else if harnesses.contains(&HarnessKind::Grok) {
                    RecordVersion::V4
                } else if harnesses.contains(&HarnessKind::Omp) || msg.provider.is_some() {
                    RecordVersion::V3
                } else {
                    Self::VERSION
                }
            }
        }
    }

    /// A kind byte, then the zstd-compressed positional msgpack body.
    #[must_use]
    pub fn serialize(&self) -> Vec<u8> {
        let (kind, body) = match self {
            Self::Message(msg) => (Self::MESSAGE_KIND, rmp_serde::to_vec(msg)),
            Self::Delete(deletion) => (Self::DELETE_KIND, rmp_serde::to_vec(deletion)),
            Self::Erased => return vec![Self::ERASED_KIND],
        };
        let mut out = vec![kind];
        let body = body.expect("thread records are always serializable");
        out.extend(
            zstd::bulk::compress(&body, RECORD_ZSTD_LEVEL)
                .expect("compressing to memory cannot fail"),
        );
        out
    }

    pub fn deserialize(bytes: &[u8], version: &RecordVersion) -> Result<Self, DecodeError> {
        let (&kind, body) = bytes.split_first().ok_or(DecodeError::Empty)?;
        if kind == Self::ERASED_KIND && body.is_empty() {
            return Ok(Self::Erased);
        }
        if kind == Self::DELETE_KIND {
            if version != &Self::VERSION {
                return Err(DecodeError::UnknownVersion(version.clone()));
            }
            let body = zstd::stream::decode_all(body).map_err(DecodeError::Decompress)?;
            let deletion: ThreadDeletion = rmp_serde::from_slice(&body)?;
            return if deletion.is_valid() {
                Ok(Self::Delete(deletion))
            } else {
                Err(DecodeError::UnknownDeletion)
            };
        }
        if kind != Self::MESSAGE_KIND {
            return Err(DecodeError::UnknownKind(kind));
        }

        match version {
            RecordVersion::V0 => Err(DecodeError::Retired(RecordVersion::V0)),
            RecordVersion::V1 => Ok(Self::Message(rmp_serde::from_slice(body)?)),
            RecordVersion::V2
            | RecordVersion::V3
            | RecordVersion::V4
            | RecordVersion::V5
            | RecordVersion::V6 => {
                let body = zstd::stream::decode_all(body).map_err(DecodeError::Decompress)?;
                Ok(Self::Message(rmp_serde::from_slice(&body)?))
            }
            other @ RecordVersion::Other(_) => Err(DecodeError::UnknownVersion(other.clone())),
        }
    }
}

impl AiSessionStore {
    /// The host this store pushes records as: the local host.
    #[must_use]
    pub const fn host_id(&self) -> HostId {
        self.host_id
    }

    /// Whether the record [`Self::push`] writes for a message with this id is stored.
    pub async fn holds(&self, id: RecordId) -> Result<bool, PushError> {
        Ok(self.store.contains(id).await?)
    }

    /// Push `msg` to this host's series, returning where it was stored.
    pub async fn push(&self, msg: &Message) -> Result<Watermark, PushError> {
        let id = msg.id;
        let record = AiSessionRecord::Message(msg.clone());
        let (bytes, version) = (record.serialize(), record.version());
        let series = RecordSeriesKey::new(self.host_id, RecordTag::AiSession);

        loop {
            let idx = self.store.last(&series).await?.map_or(0, |r| r.idx + 1);

            let record = Record::builder()
                .id(id)
                .host(Host::new(self.host_id))
                .version(version.clone())
                .tag(RecordTag::AiSession)
                .idx(idx)
                .data(DecryptedData(bytes.clone()))
                .build();

            if self.store.push_unique(&record.encrypt(&self.key)).await? {
                return Ok(Watermark { idx, record_id: id });
            }
        }
    }

    /// Append the entire selection atomically, normally as one encrypted record. The caller
    /// holds the local projection lock until the database has applied the deletion. On failure
    /// the last id tells recovery whether the transaction committed.
    pub async fn push_deletion(
        &self,
        last_id: RecordId,
        deletion: &ThreadDeletion,
    ) -> Result<(Watermark, u64), PushError> {
        if !deletion.is_valid() {
            return Err(PushError::InvalidDeletion);
        }
        let payloads = deletion.payloads().ok_or(PushError::DeletionTooLarge)?;
        let count = payloads.len() as u64;
        let series = RecordSeriesKey::new(self.host_id, RecordTag::AiSession);
        loop {
            let first = self.store.last(&series).await?.map_or(0, |r| r.idx + 1);
            let records: Vec<_> = payloads
                .iter()
                .enumerate()
                .map(|(i, payload)| {
                    let id = if i + 1 == payloads.len() {
                        last_id
                    } else {
                        RecordId(atuin_common::utils::uuid_v7())
                    };
                    Record::builder()
                        .id(id)
                        .host(Host::new(self.host_id))
                        .version(AiSessionRecord::VERSION)
                        .tag(RecordTag::AiSession)
                        .idx(first + i as u64)
                        .data(DecryptedData(payload.clone()))
                        .build()
                        .encrypt(&self.key)
                })
                .collect();
            if self.store.push_batch_unique(records.iter()).await? {
                return Ok((
                    Watermark {
                        idx: first + count - 1,
                        record_id: last_id,
                    },
                    count,
                ));
            }
            if self.holds(last_id).await? {
                return Err(eyre::eyre!("a thread deletion already used this record id").into());
            }
        }
    }

    /// [`Self::push`] each of `msgs`, in order and in one transaction: all of them or none.
    /// Returns where the last was stored, `None` for none.
    pub async fn push_all(&self, msgs: &Arc<[Message]>) -> Result<Option<Watermark>, PushError> {
        let Some(last) = msgs.last() else {
            return Ok(None);
        };
        let series = RecordSeriesKey::new(self.host_id, RecordTag::AiSession);
        let first = self.store.last(&series).await?.map_or(0, |r| r.idx + 1);
        let (all, host, key) = (Arc::clone(msgs), Host::new(self.host_id), self.key.clone());
        // Serializing and encrypting each is most of what pushing costs: across cores.
        let records = map_parallel((0..msgs.len()).collect(), move |i| {
            let record = AiSessionRecord::Message(all[i].clone());
            Record::builder()
                .id(all[i].id)
                .host(host.clone())
                .version(record.version())
                .tag(RecordTag::AiSession)
                .idx(first + i as u64)
                .data(DecryptedData(record.serialize()))
                .build()
                .encrypt(&key)
        })
        .await;
        if self.store.push_batch_unique(records.iter()).await? {
            let idx = first + msgs.len() as u64 - 1;
            return Ok(Some(Watermark {
                idx,
                record_id: last.id,
            }));
        }
        // A slot taken meanwhile, or a record stored already: one at a time, as `push` retries
        // the one and takes the other as done.
        let mut pushed = None;
        for msg in msgs.iter() {
            pushed = Some(self.push(msg).await?);
        }
        Ok(pushed)
    }

    /// Move this host's watermark onto `pushed`, the last of `count` records [`Self::push_all`]
    /// stored and the caller has since projected, so the next reprojection (each startup's)
    /// doesn't replay what capture projected as it went. Only when the watermark stands on the
    /// record just before the first of them (still the record it was, as a reprojection checks),
    /// no invalidation happened since `known`'s generation, and no reprojection is running, which
    /// moves it itself.
    ///
    /// Returns where it moved it, for the next capture's `known`: one following on from it moves
    /// it with a single write. `None` if it didn't move it: the next capture reads the generation
    /// before its push again.
    pub async fn advance_past_capture(
        &self,
        db: &AiSessionDatabase,
        known: CaptureMark,
        pushed: Watermark,
        count: u64,
    ) -> Result<Option<CaptureMark>, BuildError> {
        let Some(_running) = db.try_lock_reprojection() else {
            return Ok(None);
        };
        let series = RecordSeriesKey::new(self.host_id, RecordTag::AiSession);
        let (generation, from) = match known {
            CaptureMark::Moved { generation, mark } => {
                if mark.idx + count != pushed.idx {
                    return Ok(None);
                }
                (generation, Some(mark))
            }
            CaptureMark::Unknown(generation) => {
                let from = db.reproject_watermarks().await?.remove(&series);
                let follows = match from {
                    None => pushed.idx + 1 == count,
                    Some(mark) => {
                        mark.idx + count == pushed.idx
                            && self
                                .store
                                .idx(&series, mark.idx)
                                .await?
                                .is_some_and(|record| record.id == mark.record_id)
                    }
                };
                if !follows {
                    return Ok(None);
                }
                (generation, from)
            }
        };
        let moved = db.advance_reproject_watermark(&series, generation, from, pushed).await?;
        Ok(moved.then_some(CaptureMark::Moved {
            generation,
            mark: pushed,
        }))
    }

    /// Each of `ids` once, in their order, with what the record store holds of it.
    pub async fn load(&self, ids: &[RecordId]) -> Result<Vec<(RecordId, Loaded)>, LoadError> {
        let records = self.store.get_many(ids).await?;
        let key = self.key.clone();
        let mut stored: HashMap<RecordId, Loaded> =
            decode_parallel(records, move |record| (record.id, Self::decode(&key, &record).into()))
                .await
                .into_iter()
                .collect();
        Ok(ids
            .iter()
            .unique()
            .map(|&id| (id, stored.remove(&id).unwrap_or(Loaded::Missing)))
            .collect())
    }

    /// The first `limit` records of `series` in `range`, in order, each with its place in the
    /// series.
    ///
    /// A place with no record (one sync has yet to download) has no entry.
    pub async fn page(
        &self,
        series: &RecordSeriesKey,
        range: Range<RecordIdx>,
        limit: u64,
    ) -> Result<Vec<(RecordIdx, RecordId, Loaded)>, LoadError> {
        if range.is_empty() {
            return Ok(Vec::new());
        }
        let mut records = self.store.next(series, range.start, limit).await?;
        records.retain(|record| record.idx < range.end);
        let key = self.key.clone();
        Ok(decode_parallel(records, move |record| {
            (record.idx, record.id, Self::decode(&key, &record).into())
        })
        .await)
    }

    /// Decrypt and decode `record` with `key`: its message, with the host from its envelope, or
    /// whether a later read could get one.
    fn decode(key: &Key, record: &Record<EncryptedData>) -> Decoded {
        if record.tag != RecordTag::AiSession {
            return Decoded::Skipped;
        }

        let id = record.id;
        let host = record.host.id;

        // What becomes of a record that yields no message (for the sidecar, a held one keeps the
        // watermark below it):
        //
        // - One this key cannot decrypt is held: the key may be the stale one (the daemon loads it
        //   once, and `atuin login` or a rekey can re-encrypt the store under it), and the right
        //   one reads it later. Passing it would lose it for good. A record no key will ever
        //   decrypt (lost key, corrupted ciphertext) is held too, which costs replaying its
        //   series' later records on each reprojection, but never stops them projecting.
        // - One that decrypts but whose kind or version this build does not know is held until
        //   an upgrade.
        // - One of a version this build no longer reads (from before records stored the
        //   session's id) is skipped: no later build reads it either. Before it is decrypted,
        //   which is most of what a replay of a store full of them costs. The version is only
        //   authenticated by decrypting, so a record's version changed to v0 is skipped rather
        //   than held: no more than a server can do by withholding the record.
        // - One that decrypts to a known kind but fails to decode is skipped: decryption
        //   authenticates it, so it is exactly what its writer wrote, and no retry reads it.
        if record.version == RecordVersion::V0 {
            debug!(id = %id.0, "skipping retired ai-session record");
            return Decoded::Skipped;
        }
        let decrypted = match record.decrypt(key) {
            Ok(decrypted) => decrypted,
            Err(err) => {
                warn!(?err, id = %id.0, "failed to decrypt ai-session record, holding it back");
                return Decoded::Held;
            }
        };

        let decoded = AiSessionRecord::deserialize(&decrypted.data.0, &decrypted.version);
        let msg = match decoded {
            Ok(AiSessionRecord::Message(msg)) => msg,
            Ok(AiSessionRecord::Delete(deletion)) => return Decoded::Delete(deletion),
            Ok(AiSessionRecord::Erased) => return Decoded::Skipped,
            // Written by a newer build, which an upgrade will be able to read.
            Err(
                err @ (DecodeError::UnknownKind(_)
                | DecodeError::UnknownVersion(_)
                | DecodeError::UnknownDeletion),
            ) => {
                warn!(?err, id = %id.0, "unknown ai-session record kind or version, holding it back");
                return Decoded::Held;
            }
            Err(DecodeError::Retired(version)) => {
                debug!(id = %id.0, version = version.as_str(), "skipping retired ai-session record");
                return Decoded::Skipped;
            }
            Err(err) => {
                warn!(?err, id = %id.0, "failed to deserialize ai-session record, skipping");
                return Decoded::Skipped;
            }
        };

        if is_api_request_blob(&msg) {
            debug!(id = %id.0, "skipping a claude code api-request-blob row");
            return Decoded::Skipped;
        }

        // The record body never carries the host: its envelope does.
        Decoded::Message(Box::new(Message {
            host: Some(host),
            ..msg
        }))
    }

    /// [`Self::decode`] `record`, and prepare it for the sidecar, which the caller appends it to.
    fn project(
        key: &Key,
        record: &Record<EncryptedData>,
        format: ContentFormat,
    ) -> Result<Projected, DbError> {
        Ok(match Self::decode(key, record) {
            Decoded::Message(msg) => {
                Projected::Append(Box::new(PreparedMessage::new(*msg, format)?))
            }
            Decoded::Delete(deletion) => Projected::Delete(deletion),
            Decoded::Held => Projected::Held,
            Decoded::Skipped => Projected::Skipped,
        })
    }

    /// Replay every record into the sidecar, whatever it already holds.
    pub async fn build(&self, db: &AiSessionDatabase) -> Result<(), BuildError> {
        db.clear_reproject_watermarks().await?;
        self.reproject(db).await.map(|_| ())
    }

    /// Bring the sidecar up to date with the record store, replaying only the records past each
    /// series' [`Watermark`]. A series without one (a fresh sidecar, or watermarks cleared by a
    /// migration, maintenance command or key change) is replayed from its start, as is one
    /// rewritten under its watermark.
    ///
    /// This host's series is replayed under [`AiSessionDatabase::lock_local_projection`], which
    /// capture holds too. But a series found rewritten or deleted has what it projected forgotten
    /// ([`AiSessionDatabase::forget_host`]), which can delete rows of this host that capture
    /// dedups against: so this is for while capture is held off (startup recovery, a rebuild).
    /// Beside capture, see [`Self::reproject_beside_capture`].
    ///
    /// An invalidation landing meanwhile is noticed, and the reprojection starts over, up to
    /// `REPROJECT_PASSES` times, then fails with [`BuildError::Incomplete`]. Continues past a
    /// failed series, but reports it so callers do not enable capture against a projection
    /// missing already-persisted messages; that series' watermark stays below the failure, so
    /// the next reprojection retries it.
    pub async fn reproject(&self, db: &AiSessionDatabase) -> Result<Reprojected, BuildError> {
        self.reproject_with(db, &ReprojectProgress::default()).await
    }

    /// [`Self::reproject`], counting the records it replays into `progress` as it goes.
    pub async fn reproject_with(
        &self,
        db: &AiSessionDatabase,
        progress: &ReprojectProgress,
    ) -> Result<Reprojected, BuildError> {
        self.reproject_as(db, progress, Forgetting::HeldOff, &mut |_| async {}).await
    }

    /// [`Self::reproject`], safe beside live capture, for projecting what a sync downloaded:
    /// this host's own records can arrive from the server (a reinstall that kept its host id),
    /// and must be projected before capture, which dedups against the sidecar, pushes them again.
    ///
    /// It forgets only series whose forgetting deletes no row of this host: capture dedups a line
    /// it captured again against the row of this host it pushed for it. A series whose forgetting
    /// would (this host's own, rewritten or deleted under its watermark, or another host's that
    /// added rows to this host's sessions) is skipped, forgetting nothing, and once the other
    /// series are projected this fails with [`BuildError::ForgetHeldOff`] naming its host (the
    /// first, if several).
    ///
    /// Each page's rows not projected before are handed to `appended` once committed, until
    /// something invalidates the projection or forgets a series: what is replayed after that was
    /// projected before.
    pub async fn reproject_beside_capture<F: Future<Output = ()>>(
        &self,
        db: &AiSessionDatabase,
        mut appended: impl FnMut(Vec<NewRow>) -> F,
    ) -> Result<Reprojected, BuildError> {
        let progress = ReprojectProgress::default();
        self.reproject_as(db, &progress, Forgetting::BesideCapture, &mut appended).await
    }

    /// A migration queues only the records whose harness an older build could
    /// not identify. An interrupted replay can safely append the same rows again.
    async fn replay_harnesses(&self, db: &AiSessionDatabase) -> Result<(), BuildError> {
        let generation = db.projection_generation().await?;
        let ids = db.harness_replay().await?;
        if ids.is_empty() {
            return Ok(());
        }
        let mut held = false;
        for page in ids.chunks(usize::from(REPROJECT_PAGE)) {
            let mut records: HashMap<_, _> =
                self.store.get_many(page).await?.into_iter().map(|r| (r.id, r)).collect();
            let ordered = page.iter().filter_map(|id| records.remove(id)).collect();
            let key = self.key.clone();
            let format = db.format();
            let rows = decode_parallel(ordered, move |r| Self::project(&key, &r, format)).await;
            let mut messages = Vec::new();
            for row in rows {
                match row? {
                    Projected::Append(msg) => messages.push(*msg),
                    Projected::Held => held = true,
                    // The migration queues only message ids.
                    Projected::Delete(_) | Projected::Skipped => {}
                }
            }
            if db.append_all(messages, generation).await?.is_none() {
                return Err(BuildError::Incomplete);
            }
        }
        if !held {
            db.finish_harness_replay().await?;
        }
        Ok(())
    }

    async fn reproject_as<F: Future<Output = ()>>(
        &self,
        db: &AiSessionDatabase,
        progress: &ReprojectProgress,
        forgetting: Forgetting,
        appended: &mut impl FnMut(Vec<NewRow>) -> F,
    ) -> Result<Reprojected, BuildError> {
        let _running = db.lock_reprojection().await;
        if db.check_projection_key(&self.key.key_id().to_string()).await? {
            // Also the first time, on a fresh sidecar or one from before key tracking.
            tracing::info!("ai-session watermarks were not made with this key: replaying all");
        }
        self.replay_harnesses(db).await?;
        db.backfill_search_indexes(progress).await?;

        let mut stats = Reprojected::default();
        let mut result = None;
        let mut appended = Some(appended);
        for _ in 0..REPROJECT_PASSES {
            let to = appended.as_deref_mut();
            match self.reproject_pass(db, &mut stats, progress, forgetting, to).await {
                Ok(Pass::Done) => {
                    result = Some(Ok(()));
                    break;
                }
                Ok(Pass::Invalidated) => {
                    warn!("ai-session projection invalidated under reproject, starting over");
                    appended = None;
                }
                Err(err) => {
                    result = Some(Err(err));
                    break;
                }
            }
        }
        match result {
            Some(Err(err)) => Err(err),
            Some(Ok(())) => Ok(stats),
            None => {
                warn!(
                    "ai-session projection kept being invalidated, leaving the rest for the next \
                     one"
                );
                Err(BuildError::Incomplete)
            }
        }
    }

    async fn reproject_pass<F: Future<Output = ()>>(
        &self,
        db: &AiSessionDatabase,
        stats: &mut Reprojected,
        progress: &ReprojectProgress,
        forgetting: Forgetting,
        mut appended: Option<&mut impl FnMut(Vec<NewRow>) -> F>,
    ) -> Result<Pass, BuildError> {
        let mut marks = db.reproject_watermarks().await?;
        let mut series: Vec<(RecordSeriesKey, RecordIdx)> = self
            .store
            .status()
            .await?
            .hosts
            .into_iter()
            .filter_map(|(host, tags)| {
                let last = *tags.get(&RecordTag::AiSession)?;
                Some((RecordSeriesKey::new(host, RecordTag::AiSession), last))
            })
            .collect();
        series.sort();

        // At most this many records to read; fewer when a series turns out rewritten and starts
        // over, which reads more.
        let pending = series
            .iter()
            .map(|(series, last)| {
                let start = marks.get(series).map_or(0, |mark| mark.idx + 1);
                (last + 1).saturating_sub(start)
            })
            .sum();
        progress.start(pending);

        let mut pass = Pass::Done;
        let mut failure = None;
        // A series this must not forget (beside capture) is skipped, and left to the caller once
        // the rest is projected.
        let mut held_off = None;
        for (series, last) in series {
            let mark = marks.remove(&series);
            let to = appended.as_deref_mut();
            let replayed = self
                .reproject_series(db, &series, last, mark, stats, progress, forgetting, to)
                .await;
            match replayed {
                Ok(Pass::Done) => {}
                Ok(Pass::Invalidated) => {
                    pass = Pass::Invalidated;
                    appended = None;
                }
                Err(BuildError::ForgetHeldOff(host)) => {
                    held_off.get_or_insert(host);
                }
                Err(err) => {
                    warn!(?err, host = %series.host_id, "failed to reproject ai-session records");
                    failure = Some(err);
                }
            }
        }

        // Watermarks left over belong to series with no records at all any more: that host's
        // store was deleted. Forget them, so records arriving for it again replay from the start.
        for (series, _) in marks {
            if series.tag == RecordTag::AiSession {
                warn!(host = %series.host_id, "ai-session records vanished from the record store");
                match self.forget_host(db, series.host_id, forgetting).await {
                    Ok(true) => pass = Pass::Invalidated,
                    Ok(false) => {}
                    Err(BuildError::ForgetHeldOff(host)) => {
                        held_off.get_or_insert(host);
                        continue;
                    }
                    Err(err) => return Err(err),
                }
                stats.restarted += 1;
            }
        }

        if let Some(host) = held_off {
            return Err(BuildError::ForgetHeldOff(host));
        }
        failure.map_or(Ok(pass), Err)
    }

    /// [`AiSessionDatabase::forget_host`], under the local projection lock for this host. Beside
    /// capture, only if that deletes no row of this host (else [`BuildError::ForgetHeldOff`]).
    async fn forget_host(
        &self,
        db: &AiSessionDatabase,
        host: HostId,
        forgetting: Forgetting,
    ) -> Result<bool, BuildError> {
        match forgetting {
            Forgetting::HeldOff => {
                let _local = self.lock_if_local(db, host).await;
                Ok(db.forget_host(host).await?)
            }
            Forgetting::BesideCapture => db
                .forget_host_sparing(host, Some(self.host_id))
                .await?
                .ok_or(BuildError::ForgetHeldOff(host)),
        }
    }

    /// Capture's lock when `host` is this one: see [`AiSessionDatabase::lock_local_projection`].
    async fn lock_if_local(
        &self,
        db: &AiSessionDatabase,
        host: HostId,
    ) -> Option<tokio::sync::OwnedMutexGuard<()>> {
        if host == self.host_id {
            Some(db.lock_local_projection().await)
        } else {
            None
        }
    }

    /// Replay `series` past `mark`. [`Pass::Invalidated`] when an invalidation stopped it, or it
    /// forgot other hosts' watermarks, so that the reprojection goes round again.
    #[expect(clippy::too_many_arguments)]
    async fn reproject_series<F: Future<Output = ()>>(
        &self,
        db: &AiSessionDatabase,
        series: &RecordSeriesKey,
        last: RecordIdx,
        mark: Option<Watermark>,
        stats: &mut Reprojected,
        progress: &ReprojectProgress,
        forgetting: Forgetting,
        mut appended: Option<&mut impl FnMut(Vec<NewRow>) -> F>,
    ) -> Result<Pass, BuildError> {
        let mut pass = Pass::Done;
        let (start, mut from) = match mark {
            None => (0, None),
            Some(mark) => match self.store.idx(series, mark.idx).await? {
                // Still the record it was: everything up to it is projected.
                Some(record) if record.id == mark.record_id => (mark.idx + 1, Some(mark)),
                // Reset, truncated or rewritten under the watermark: what it covered is no longer
                // what the store holds, so start over.
                _ => {
                    warn!(
                        host = %series.host_id,
                        idx = mark.idx,
                        "ai-session records rewritten under the watermark, replaying the host"
                    );
                    // What the old series projected may no longer be in it. This forgets the
                    // series' watermark too.
                    if self.forget_host(db, series.host_id, forgetting).await? {
                        pass = Pass::Invalidated;
                    }
                    appended = None;
                    stats.restarted += 1;
                    (0, None)
                }
            },
        };
        if start > last {
            return Ok(pass);
        }

        // Read before replaying anything: an invalidation after this stops the watermark moving.
        let generation = db.projection_generation().await?;
        let mut next = start;
        // A held record keeps the watermark below it (see `decode`), and so does a
        // hole in the series: a record missing there (not downloaded yet, as sync can fetch a
        // series' records out of order) would never be replayed if the watermark passed it.
        // Records past either are still replayed, which a later replay repeats idempotently.
        let mut held = false;
        // Records are only read under the lock (see `lock_if_local`), so never one capture has
        // pushed but not yet appended. One read but not yet appended is to capture as one not yet
        // read: as every page after the one replaying is, between pages.
        let mut page = {
            let _local = self.lock_if_local(db, series.host_id).await;
            self.read_page(series, next, db.format()).await?
        };
        while let Some(&(tail, _, _)) = page.last() {
            let page_len = page.len() as u64;
            let mut expected = next;
            next = tail + 1;

            let mut to = None;
            let mut msgs = Vec::with_capacity(page.len());
            let mut deletions = Vec::new();
            for (idx, record_id, projected) in page {
                if idx != expected {
                    held = true;
                }
                expected = idx + 1;
                match projected? {
                    Projected::Append(msg) => msgs.push(*msg),
                    Projected::Delete(deletion) => deletions.push(deletion),
                    Projected::Held => held = true,
                    Projected::Skipped => {}
                }
                if !held {
                    to = Some(Watermark { idx, record_id });
                }
            }

            // Per page rather than per series, so capture never waits long. The page is appended
            // in one transaction (committing each row alone is most of a replay's cost), while
            // the next one is read and decoded.
            // A remote deletion changes capture's deduplication keys too. Serialize it with
            // capture from the deduplication check through the local push.
            let local = if deletions.is_empty() {
                self.lock_if_local(db, series.host_id).await
            } else {
                Some(db.lock_local_projection().await)
            };
            let (new, following) = tokio::join!(
                db.project_page(msgs, deletions, generation),
                self.read_page(series, next, db.format())
            );
            drop(local);
            let Some(new) = new? else {
                warn!(host = %series.host_id, "ai-session sidecar invalidated under reproject");
                return Ok(Pass::Invalidated);
            };
            if let Some(appended) = appended.as_mut()
                && !new.is_empty()
            {
                appended(new).await;
            }
            stats.replayed += page_len;
            progress.replayed.fetch_add(page_len, Ordering::Relaxed);

            // Every append up to `to` has committed, in the same database: a watermark that
            // survives a crash implies the appends it covers do too.
            if let Some(to) = to {
                if !db.advance_reproject_watermark(series, generation, from, to).await? {
                    warn!(host = %series.host_id, "ai-session watermark invalidated under reproject");
                    return Ok(Pass::Invalidated);
                }
                from = Some(to);
            }
            page = following?;
        }

        Ok(pass)
    }

    /// The page of `series` from `from`: each record's place in it, and what replaying it does,
    /// decoded and prepared across cores.
    async fn read_page(
        &self,
        series: &RecordSeriesKey,
        from: RecordIdx,
        format: ContentFormat,
    ) -> Result<Vec<(RecordIdx, RecordId, Result<Projected, DbError>)>, BuildError> {
        let records = self.store.next(series, from, u64::from(REPROJECT_PAGE)).await?;
        let key = self.key.clone();
        Ok(decode_parallel(records, move |record| {
            (record.idx, record.id, Self::project(&key, &record, format))
        })
        .await)
    }
}

/// What [`AiSessionStore::reproject`] did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reprojected {
    /// Records read and replayed into the sidecar (duplicates included).
    pub replayed: u64,
    /// Series found rewritten or deleted under their watermark, and so replayed from the start.
    pub restarted: u64,
}

/// How far a running [`AiSessionStore::reproject_with`] has got, readable from other tasks
/// meanwhile. Cheap to clone: clones share the counts.
#[derive(Debug, Clone, Default)]
pub struct ReprojectProgress {
    replayed: Arc<AtomicU64>,
    pending: Arc<AtomicU64>,
}

impl ReprojectProgress {
    /// A pass begins, with `pending` records to read: counting starts again from none.
    pub(super) fn start(&self, pending: u64) {
        self.replayed.store(0, Ordering::Relaxed);
        self.pending.store(pending, Ordering::Relaxed);
    }

    /// Record `count` items processed in the current pass.
    pub(super) fn advance(&self, count: u64) {
        self.replayed.fetch_add(count, Ordering::Relaxed);
    }

    /// Count from none again, before a reprojection that has yet to start its first pass.
    pub fn clear(&self) {
        self.start(0);
    }

    /// Records replayed so far in this pass, and how many it set out to read. The first can pass
    /// the second when a series found rewritten is replayed from its start.
    #[must_use]
    pub fn get(&self) -> (u64, u64) {
        (self.replayed.load(Ordering::Relaxed), self.pending.load(Ordering::Relaxed))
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

/// What a stored record holds for this build, as [`AiSessionStore::decode`] reads it.
#[derive(Debug)]
enum Decoded {
    Message(Box<Message>),
    Delete(ThreadDeletion),
    Held,
    Skipped,
}

impl From<Decoded> for Loaded {
    fn from(decoded: Decoded) -> Self {
        match decoded {
            Decoded::Message(msg)
                if msg.content.iter().any(|c| matches!(c, Content::Unknown(_))) =>
            {
                Self::Held
            }
            Decoded::Message(msg) => Self::Message(msg),
            Decoded::Held => Self::Held,
            Decoded::Skipped | Decoded::Delete(_) => Self::Skipped,
        }
    }
}

/// What replaying one record does to the sidecar.
#[derive(Debug)]
enum Projected {
    Append(Box<PreparedMessage>),
    Delete(ThreadDeletion),
    /// Can never be projected (not ai-session, or authentic but undecodable): pass over it.
    Skipped,
    /// Cannot be projected with this key or by this build: replay it again (with another key,
    /// or after an upgrade), so hold the watermark below it.
    Held,
}

/// Whether a reprojection may delete rows of this host when it forgets a series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Forgetting {
    /// Capture is held off (the store is recovering), so it may.
    HeldOff,
    /// Capture runs, and dedups against this host's rows: it must not.
    BesideCapture,
}

/// How a reprojection pass, or its replay of one series, ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pass {
    Done,
    /// An invalidation cleared watermarks it had read or was moving: go round again.
    Invalidated,
}

#[cfg(test)]
mod tests {
    use std::ops::Range;

    use atuin_common::harnesstools::session::{Content, Role, UnknownBlock};
    use atuin_domain::record::HostId;
    use futures::TryStreamExt;
    use jiff::Timestamp;
    use proptest::prelude::*;
    use rstest::*;

    use super::{
        AiSessionRecord, AiSessionStore, BuildError, DecryptedData, Host, Key, Loaded, Record,
        RecordId, RecordSeriesKey, RecordTag, RecordVersion, Reprojected, SqliteStore, Watermark,
    };
    use crate::ai_session::{
        AiSessionDatabase, HarnessKind, HarnessSession, Message, NativeSessionId, SearchTerms,
        SessionFilter, SourceId, ThreadDeletion,
    };
    use crate::settings::test_local_timeout;

    fn hid() -> HostId {
        HostId(atuin_common::utils::uuid_v7())
    }

    fn key() -> Key {
        Key::from([0u8; 32])
    }

    fn sample_message() -> Message {
        Message::builder()
            .id(atuin_domain::record::RecordId(atuin_common::utils::uuid_v7()))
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
            .id(atuin_domain::record::RecordId(atuin_common::utils::uuid_v7()))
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

    fn ordered_messages(session: &HarnessSession) -> Vec<Message> {
        (0..3).map(|i| message_in(session, i, &format!("message {i}"))).collect()
    }

    fn arb_content() -> impl Strategy<Value = Content> {
        "[a-zA-Z0-9 ]{0,16}".prop_map(Content::Text)
    }

    fn arb_message() -> impl Strategy<Value = Message> {
        ("[a-z0-9]{1,8}", "[a-z0-9]{1,8}", proptest::collection::vec(arb_content(), 0..3)).prop_map(
            |(native_session, source_id, content)| {
                Message::builder()
                    .id(atuin_domain::record::RecordId(atuin_common::utils::uuid_v7()))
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

    #[rstest]
    #[tokio::test]
    async fn push_then_read_back_one_message() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let s = AiSessionStore::builder().store(store.clone()).host_id(hid()).key(key()).build();
        let msg = sample_message();
        let pushed = s.push(&msg).await.unwrap();

        assert_eq!(
            pushed.record_id, msg.id,
            "push must return the message's own id, not a re-minted one"
        );
        assert_eq!(pushed.idx, 0);

        let recs = store.all_tagged(&RecordTag::AiSession).await.unwrap();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].id, msg.id, "record envelope id must match the message id");
        let decrypted = recs[0].decrypt(&key()).unwrap();
        let AiSessionRecord::Message(got) =
            AiSessionRecord::deserialize(&decrypted.data.0, &decrypted.version).unwrap()
        else {
            panic!("expected a message")
        };
        assert_eq!(got.id, msg.id, "stored record body id must match the message id");
        assert_eq!(got.session, msg.session);
    }

    #[rstest]
    fn record_body_roundtrips() {
        proptest!(|(m in arb_message())| {
            let bytes = AiSessionRecord::Message(m.clone()).serialize();
            let AiSessionRecord::Message(back) =
                AiSessionRecord::deserialize(&bytes, &AiSessionRecord::VERSION).unwrap() else { panic!("expected a message") };
            prop_assert_eq!(m, back);
        });
    }

    fn with_patch() -> Message {
        use atuin_common::harnesstools::session::{Change, FilePatch, Hunk, Patch};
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

    /// A message holding a patch round-trips through its record.
    #[rstest]
    #[tokio::test]
    async fn a_patch_round_trips() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let s = AiSessionStore::builder().store(store.clone()).host_id(hid()).key(key()).build();
        let msg = with_patch();
        s.push(&msg).await.unwrap();
        let recs = store.all_tagged(&RecordTag::AiSession).await.unwrap();
        let decrypted = recs[0].decrypt(&key()).unwrap();
        let AiSessionRecord::Message(got) =
            AiSessionRecord::deserialize(&decrypted.data.0, &decrypted.version).unwrap()
        else {
            panic!("expected a message")
        };
        assert_eq!(got, msg);
    }

    /// `sample_message`, with a block after its text of a kind that a newer build added.
    fn with_unknown_block() -> Message {
        let mut msg = sample_message();
        msg.content.push(Content::Unknown(UnknownBlock {
            kind: "Undone".to_owned(),
            value: Some(serde_json::json!(["u1"])),
        }));
        msg
    }

    /// A message can hold a block of a kind that this build doesn't know, from a newer build's
    /// record. Such a message is stored as v6, so v5 readers hold it rather than skip it. It reads
    /// back with the block as it was. It projects into the sidecar the same way. Octavo doesn't
    /// get the message yet. Octavo keeps the first copy of a message, so the message waits for a
    /// build that knows the block.
    #[rstest]
    #[tokio::test]
    async fn a_message_with_an_unknown_block_is_kept_whole() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let s = AiSessionStore::builder().store(store.clone()).host_id(hid()).key(key()).build();
        let msg = with_unknown_block();
        s.push(&msg).await.unwrap();

        let recs = store.all_tagged(&RecordTag::AiSession).await.unwrap();
        let decrypted = recs[0].decrypt(&key()).unwrap();
        assert_eq!(decrypted.version, RecordVersion::V6);
        let AiSessionRecord::Message(got) =
            AiSessionRecord::deserialize(&decrypted.data.0, &decrypted.version).unwrap()
        else {
            panic!("expected a message")
        };
        assert_eq!(got, msg);

        let db = AiSessionDatabase::in_memory().await.unwrap();
        s.build(&db).await.unwrap();
        let projected: Vec<_> = db.messages(&msg.session).try_collect().await.unwrap();
        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].content, msg.content);

        let loaded = s.load(&[msg.id]).await.unwrap();
        assert_eq!(loaded, vec![(msg.id, Loaded::Held)]);
    }

    /// A row capture made of a Claude Code `api-request-blob` is not projected; a title row,
    /// also id-less, still is, and so is a parentless synthetic-id line atuin wrote, which has a
    /// `cwd`.
    #[rstest]
    #[tokio::test]
    async fn build_skips_api_request_blob_rows() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let s = AiSessionStore::builder().store(store).host_id(hid()).key(key()).build();

        let handle = sample_handle();
        let row = |source_id: &str, parent: Option<&str>, role: Role| {
            let mut m = message_in(&handle, 0, "Tool loaded.");
            m.source_id = SourceId::from(source_id.to_owned());
            m.parent_source_id = parent.map(|p| SourceId::from(p.to_owned()));
            m.role = role;
            m
        };
        for m in [
            row("u1", None, Role::User),
            row("u2", Some("u1"), Role::Assistant),
            row("syn-00000000000000a1", None, Role::Other("ai-title".to_owned())),
            row("syn-00000000000000b1", None, Role::User),
            row("syn-00000000000000b2", None, Role::Assistant),
            row("syn-00000000000000b3", None, Role::System),
            row("syn-00000000000000b4", None, Role::Tool),
        ] {
            s.push(&m).await.unwrap();
        }
        let mut written = row("syn-00000000000000c1", None, Role::User);
        written.cwd = Some("/work".into());
        s.push(&written).await.unwrap();

        let db = AiSessionDatabase::in_memory().await.unwrap();
        s.build(&db).await.unwrap();

        let rows: Vec<_> = db.messages(&handle).try_collect().await.unwrap();
        let mut ids: Vec<_> = rows.iter().map(|m| m.source_id.as_ref().to_owned()).collect();
        ids.sort();
        assert_eq!(ids, ["syn-00000000000000a1", "syn-00000000000000c1", "u1", "u2"]);
    }

    #[rstest]
    #[tokio::test]
    async fn an_upgrade_recovers_kimi_below_the_watermark() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let s = AiSessionStore::builder().store(store).host_id(hid()).key(key()).build();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("threads.db");
        let db = AiSessionDatabase::open(&path).await.unwrap();
        let mut msg = sample_message();
        msg.session.harness = HarnessKind::Kimi;
        s.push(&msg).await.unwrap();
        let mut child = message_in(&sample_handle(), 1, "continued");
        child.session.harness = HarnessKind::Codex;
        child.parent = Some(msg.session.clone());
        child.parent_kind = Some(atuin_common::harnesstools::session::ParentKind::Continuation);
        s.push(&child).await.unwrap();
        let mut grandchild = message_in(&sample_handle(), 2, "again");
        grandchild.session.harness = HarnessKind::ClaudeCode;
        grandchild.parent = Some(child.session.clone());
        grandchild.parent_kind = child.parent_kind;
        s.push(&grandchild).await.unwrap();
        let known = sample_message();
        s.push(&known).await.unwrap();
        s.reproject(&db).await.unwrap();
        let marks = db.reproject_watermarks().await.unwrap();
        let raw = atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        db.close().await;
        let pool = raw.pool();
        atuin_common::db::query("UPDATE sessions SET harness = 0 WHERE harness = 13")
            .execute(pool)
            .await
            .unwrap();
        atuin_common::db::query("UPDATE messages SET harness = 0 WHERE harness = 13")
            .execute(pool)
            .await
            .unwrap();
        for sql in [
            "UPDATE sessions SET parent_harness = 0 WHERE parent_harness = 13",
            "UPDATE sessions SET root_harness = 0 WHERE root_harness = 13",
            "UPDATE messages SET parent_harness = 0 WHERE parent_harness = 13",
        ] {
            atuin_common::db::query(sql).execute(pool).await.unwrap();
        }
        atuin_common::db::query("DROP TABLE harness_replay").execute(pool).await.unwrap();
        atuin_common::db::query("DROP INDEX sessions_session_id").execute(pool).await.unwrap();
        atuin_common::db::query("DROP INDEX sessions_atuin_id").execute(pool).await.unwrap();
        atuin_common::db::query("DELETE FROM _sqlx_migrations WHERE version >= 20")
            .execute(pool)
            .await
            .unwrap();
        let db = AiSessionDatabase::open(&path).await.unwrap();
        assert_eq!(db.harness_replay().await.unwrap(), [msg.id, child.id]);
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 0);
        assert!(db.harness_replay().await.unwrap().is_empty());
        let handles = db.session_handles().await.unwrap();
        assert_eq!(handles.len(), 4);
        let parent = db.get_session(&msg.session).await.unwrap().unwrap();
        let continued = db.get_session(&child.session).await.unwrap().unwrap();
        assert_eq!(continued.parent_atuin_id, Some(parent.atuin_id));
        assert_eq!(continued.group(), &msg.session);
        let deeper = db.get_session(&grandchild.session).await.unwrap().unwrap();
        assert_eq!(deeper.group(), &msg.session);
        let found: Vec<_> = db
            .search(SearchTerms::All(vec!["continued".into()]), &SessionFilter::default(), 0)
            .map_ok(|m| m.session.group().clone())
            .try_collect()
            .await
            .unwrap();
        assert_eq!(found, [msg.session]);
        assert!(handles.contains(&known.session));
        assert_eq!(marks, db.reproject_watermarks().await.unwrap());
    }

    #[rstest]
    #[tokio::test]
    async fn build_recovers_session_title_from_message_records() {
        // Titles live only on the Started event, which is never synced; denormalising them onto the
        // message record (Message::session_title) is what lets a reproject on another machine --
        // records only, no sidecar -- recover the title.
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let s = AiSessionStore::builder().store(store).host_id(hid()).key(key()).build();

        let handle = sample_handle();
        let mut untitled = message_in(&handle, 0, "hello");
        untitled.session_title = None;
        let mut titled = message_in(&handle, 1, "world");
        titled.session_title = Some("My Session".to_owned());
        s.push(&untitled).await.unwrap();
        s.push(&titled).await.unwrap();

        let db = AiSessionDatabase::in_memory().await.unwrap();
        s.build(&db).await.unwrap();

        let sess = db.get_session(&handle).await.unwrap().unwrap();
        assert_eq!(sess.title.as_deref(), Some("My Session"));
    }

    /// A store of `hosts` ai-session writers sharing one record store.
    fn writers(store: &SqliteStore, hosts: usize) -> Vec<AiSessionStore> {
        (0..hosts)
            .map(|_| {
                AiSessionStore::builder().store(store.clone()).host_id(hid()).key(key()).build()
            })
            .collect()
    }

    fn session_named(name: &str) -> HarnessSession {
        HarnessSession {
            harness: HarnessKind::ClaudeCode,
            session: NativeSessionId::from(name.to_owned()),
        }
    }

    async fn push_range(s: &AiSessionStore, session: &HarnessSession, range: Range<i64>) {
        for i in range {
            s.push(&message_in(session, i, &format!("message {i}"))).await.unwrap();
        }
    }

    async fn count(db: &AiSessionDatabase, session: &HarnessSession) -> Option<u64> {
        db.get_session(session).await.unwrap().map(|s| s.message_count)
    }

    async fn mark(db: &AiSessionDatabase, s: &AiSessionStore) -> Option<Watermark> {
        let series = RecordSeriesKey::new(s.host_id, RecordTag::AiSession);
        db.reproject_watermarks().await.unwrap().remove(&series)
    }

    #[rstest]
    #[case::delete_first(true)]
    #[case::capture_first(false)]
    #[tokio::test]
    async fn encrypted_deletions_survive_late_imports_and_rebuilds(#[case] delete_first: bool) {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [a, b] = <[_; 2]>::try_from(writers(&store, 2)).ok().unwrap();
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let (one, two, kept) = (session_named("one"), session_named("two"), session_named("three"));
        let batch = ThreadDeletion::Threads(vec![one.clone(), two.clone()]);
        let message = ThreadDeletion::Message {
            session: kept.clone(),
            source_id: SourceId::from("source-1".to_owned()),
            parent_source_id: None,
            atuin_id: None,
            cwd_at: None,
            calls: Vec::new(),
        };
        let capture = async || {
            for session in [&one, &two, &kept] {
                push_range(&a, session, 0..3).await;
            }
            a.reproject(&db).await.unwrap();
        };
        let delete = async || {
            let id = || RecordId(atuin_common::utils::uuid_v7());
            let (first, size) = b.push_deletion(id(), &batch).await.unwrap();
            assert_eq!(size, 1);
            assert_eq!(first.idx, 0);
            let (second, size) = b.push_deletion(id(), &message).await.unwrap();
            assert_eq!(size, 1);
            assert_eq!(second.idx, 1);
            b.reproject(&db).await.unwrap();
            assert_eq!(mark(&db, &b).await, Some(second));
        };
        if delete_first {
            delete().await;
            capture().await;
        } else {
            capture().await;
            delete().await;
        }
        assert_eq!(store.all_tagged(&RecordTag::AiSession).await.unwrap().len(), 11);
        assert_eq!(count(&db, &one).await, None);
        assert_eq!(count(&db, &two).await, None);
        assert_eq!(count(&db, &kept).await, Some(2));

        // Another installation recaptures the same lines under new record ids.
        push_range(&b, &one, 0..4).await;
        push_range(&b, &kept, 0..4).await;
        for reset in [false, true] {
            if reset {
                db.reset().await.unwrap();
            }
            a.reproject(&db).await.unwrap();
            assert_eq!(count(&db, &one).await, None);
            assert_eq!(count(&db, &two).await, None);
            assert_eq!(count(&db, &kept).await, Some(3));
            assert!(
                !db.contains_message(&kept, &SourceId::from("source-1".to_string())).await.unwrap()
            );
            assert_eq!(b.reproject(&db).await.unwrap().replayed, 0);
        }
    }

    #[rstest]
    fn unrecognized_deletion_targets_are_held_for_a_later_build() {
        let mut unknown = sample_handle();
        unknown.harness = HarnessKind::Unknown;
        let record =
            AiSessionRecord::Delete(ThreadDeletion::Threads(vec![sample_handle(), unknown]));
        assert!(matches!(
            AiSessionRecord::deserialize(&record.serialize(), &record.version()),
            Err(super::DecodeError::UnknownDeletion)
        ));
    }

    #[rstest]
    #[tokio::test]
    async fn reproject_replays_only_records_past_the_watermark() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        let handle = sample_handle();
        let db = AiSessionDatabase::in_memory().await.unwrap();

        // A fresh sidecar has no watermark: everything is replayed.
        push_range(&s, &handle, 0..3).await;
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 3);
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(2));

        push_range(&s, &handle, 3..5).await;
        let stats = s.reproject(&db).await.unwrap();
        assert_eq!(stats, Reprojected {
            replayed: 2,
            restarted: 0
        });
        assert_eq!(count(&db, &handle).await, Some(5));
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(4));

        // Nothing new, nothing replayed.
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 0);
    }

    #[rstest]
    #[tokio::test]
    async fn cleared_watermark_replays_everything() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [a, b] = <[_; 2]>::try_from(writers(&store, 2)).ok().unwrap();
        let (one, two) = (session_named("one"), session_named("two"));
        push_range(&a, &one, 0..3).await;
        push_range(&b, &two, 0..2).await;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let db = AiSessionDatabase::open(&path).await.unwrap();
        assert_eq!(a.reproject(&db).await.unwrap().replayed, 5);

        // The contract for a migration needing a backfill: empty the table, get a full replay.
        let raw = atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        atuin_common::db::query("DELETE FROM reproject_watermark;")
            .execute(raw.pool())
            .await
            .unwrap();
        assert_eq!(a.reproject(&db).await.unwrap().replayed, 5);
        // The replay is idempotent.
        assert_eq!(count(&db, &one).await, Some(3));
        assert_eq!(count(&db, &two).await, Some(2));

        // As does an explicit full build.
        a.build(&db).await.unwrap();
        assert_eq!(count(&db, &one).await, Some(3));
        assert_eq!(a.reproject(&db).await.unwrap().replayed, 0);
    }

    #[rstest]
    #[tokio::test]
    async fn invalidating_a_sidecar_on_disk_forces_a_full_replay() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        // Nothing to invalidate yet: must neither fail nor create the file.
        AiSessionDatabase::invalidate_projection(&path).await.unwrap();
        assert!(!path.exists());

        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        push_range(&s, &sample_handle(), 0..3).await;
        let db = AiSessionDatabase::open(&path).await.unwrap();
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 3);

        AiSessionDatabase::invalidate_projection(&path).await.unwrap();
        assert_eq!(mark(&db, &s).await, None);
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 3);
        assert_eq!(count(&db, &sample_handle()).await, Some(3));
    }

    /// `atuin store purge` deletes the records the key cannot decrypt, projected earlier under
    /// the key they were made with. Resetting the sidecar and reprojecting leaves no trace of
    /// them in listings or search, and keeps the rest.
    #[rstest]
    #[tokio::test]
    async fn purged_records_leave_the_sidecar_once_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let old_key = Key::from([7u8; 32]);
        let writer = |key: Key| {
            AiSessionStore::builder().store(store.clone()).host_id(hid()).key(key).build()
        };
        let (old, new) = (writer(old_key), writer(key()));
        let (purged, kept) = (session_named("purged"), session_named("kept"));
        for i in 0..2 {
            old.push(&message_in(&purged, i, "zebra crossing")).await.unwrap();
            new.push(&message_in(&kept, i, "zebra stripes")).await.unwrap();
        }
        // Projected under the old key, then under the new one: both sessions are in.
        let db = AiSessionDatabase::open(&path).await.unwrap();
        old.reproject(&db).await.unwrap();
        new.reproject(&db).await.unwrap();
        assert_eq!(db.list_sessions(&SessionFilter::default()).await.unwrap().len(), 2);

        store.purge(&key()).await.unwrap();
        db.reset().await.unwrap();
        assert!(db.list_sessions(&SessionFilter::default()).await.unwrap().is_empty());
        new.reproject(&db).await.unwrap();

        let listed: Vec<_> = db
            .list_sessions(&SessionFilter::default())
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.handle)
            .collect();
        assert_eq!(listed, std::slice::from_ref(&kept));
        let found: Vec<_> = db
            .search(SearchTerms::All(vec!["zebra".into()]), &SessionFilter::default(), 0)
            .map_ok(|m| m.session.handle)
            .try_collect()
            .await
            .unwrap();
        assert_eq!(found, std::slice::from_ref(&kept), "the purged session left the index");
        assert_eq!(count(&db, &kept).await, Some(2));
        assert_eq!(new.reproject(&db).await.unwrap().replayed, 0, "watermarks are back");
    }

    /// Resetting keeps what capture has read of each native transcript: the records hold it.
    #[rstest]
    #[tokio::test]
    async fn resetting_keeps_capture_checkpoints() {
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let checkpoint = atuin_common::harnesstools::session::Checkpoint {
            at: 42,
            digest: 7,
            generation: 0,
        };
        db.set_checkpoint(&sample_handle(), checkpoint).await.unwrap();
        db.reset().await.unwrap();
        assert_eq!(db.checkpoint(&sample_handle()).await.unwrap(), Some(checkpoint));
    }

    /// A watermark row that cannot be read is replaced by the one the replay it causes writes,
    /// not left standing in its way so the series is replayed on every reprojection.
    #[rstest]
    #[case::bad_record_id("0", "'not-a-uuid'")]
    #[case::negative_idx("-1", "?2")]
    #[case::text_idx("'seven'", "?2")]
    #[tokio::test]
    async fn a_malformed_watermark_is_replaced(#[case] idx: &str, #[case] record_id: &str) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        push_range(&s, &sample_handle(), 0..3).await;
        let db = AiSessionDatabase::open(&path).await.unwrap();
        // Replayed once, so the key is known and the next reprojection trusts the watermarks.
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 3);

        let raw = atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        let sql = format!(
            "UPDATE reproject_watermark SET idx = {idx}, record_id = {record_id} WHERE host = ?1 \
             AND tag = ?3"
        );
        atuin_common::db::query(sqlx::AssertSqlSafe(sql))
            .bind(s.host_id.as_hyphenated().to_string())
            .bind(atuin_common::utils::uuid_v7().as_hyphenated().to_string())
            .bind(RecordTag::AiSession.as_str())
            .execute(raw.pool())
            .await
            .unwrap();
        assert_eq!(mark(&db, &s).await, None, "a malformed watermark reads as none");

        assert_eq!(s.reproject(&db).await.unwrap().replayed, 3);
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(2), "the replay wrote a watermark");
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 0, "and the next one trusts it");
        assert_eq!(count(&db, &sample_handle()).await, Some(3));
    }

    #[rstest]
    #[tokio::test]
    async fn a_series_rewritten_under_the_watermark_is_replayed_from_the_start() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [a, b] = <[_; 2]>::try_from(writers(&store, 2)).ok().unwrap();
        let (old, new, other) = (session_named("old"), session_named("new"), session_named("b"));
        push_range(&a, &old, 0..5).await;
        push_range(&b, &other, 0..2).await;
        let db = AiSessionDatabase::in_memory().await.unwrap();
        a.reproject(&db).await.unwrap();

        // Host a's store is reset and starts over: idx goes backwards, below the watermark.
        for r in store.all_tagged(&RecordTag::AiSession).await.unwrap() {
            if r.host.id == a.host_id {
                store.delete(r.id).await.unwrap();
            }
        }
        push_range(&a, &new, 0..2).await;
        let stats = a.reproject(&db).await.unwrap();
        // Only host a is replayed, and from its start.
        assert_eq!(stats, Reprojected {
            replayed: 2,
            restarted: 1
        });
        assert_eq!(count(&db, &new).await, Some(2));
        assert_eq!(count(&db, &old).await, None, "what the old series projected is gone");
        assert_eq!(count(&db, &other).await, Some(2), "other hosts' sessions stay");
        assert_eq!(mark(&db, &a).await.map(|m| m.idx), Some(1));

        // Rewritten to the same length or longer with different records: idx alone would not
        // tell, the record id at the watermark does.
        for r in store.all_tagged(&RecordTag::AiSession).await.unwrap() {
            if r.host.id == a.host_id {
                store.delete(r.id).await.unwrap();
            }
        }
        let renamed = session_named("renamed");
        push_range(&a, &renamed, 0..3).await;
        let stats = a.reproject(&db).await.unwrap();
        assert_eq!(stats, Reprojected {
            replayed: 3,
            restarted: 1
        });
        assert_eq!(count(&db, &renamed).await, Some(3));
        assert_eq!(count(&db, &new).await, None);

        // Deleted outright: the watermark goes, and so records arriving again replay in full.
        for r in store.all_tagged(&RecordTag::AiSession).await.unwrap() {
            if r.host.id == a.host_id {
                store.delete(r.id).await.unwrap();
            }
        }
        assert_eq!(a.reproject(&db).await.unwrap().restarted, 1);
        assert_eq!(mark(&db, &a).await, None);
        assert_eq!(count(&db, &renamed).await, None);
        assert_eq!(count(&db, &other).await, Some(2));
        assert!(mark(&db, &b).await.is_some(), "other hosts keep theirs");
    }

    #[rstest]
    #[tokio::test]
    async fn watermark_never_passes_a_failed_append_and_the_replay_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        let handle = sample_handle();
        push_range(&s, &handle, 0..3).await;
        let db = AiSessionDatabase::open(&path).await.unwrap();
        s.reproject(&db).await.unwrap();
        let before = mark(&db, &s).await;

        // The sidecar dies partway through the next page, which is appended in one transaction:
        // none of it commits, source-3 before the failure included.
        push_range(&s, &handle, 3..6).await;
        let fault =
            atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        atuin_common::db::query(
            "CREATE TRIGGER fail_write BEFORE INSERT ON messages WHEN NEW.source_id = 'source-4' \
             BEGIN SELECT RAISE(FAIL, 'injected failure'); END",
        )
        .execute(fault.pool())
        .await
        .unwrap();
        assert!(s.reproject(&db).await.is_err());
        assert_eq!(count(&db, &handle).await, Some(3), "the page rolled back whole");
        assert_eq!(mark(&db, &s).await, before, "the watermark must not pass what failed");

        // A restart replays the page from the old watermark.
        drop(db);
        atuin_common::db::query("DROP TRIGGER fail_write").execute(fault.pool()).await.unwrap();
        let db = AiSessionDatabase::open(&path).await.unwrap();
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 3);
        assert_eq!(count(&db, &handle).await, Some(6));
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(5));
    }

    #[rstest]
    #[tokio::test]
    async fn a_watermark_never_moves_across_an_invalidation() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        let handle = sample_handle();
        push_range(&s, &handle, 0..2).await;
        let db = AiSessionDatabase::in_memory().await.unwrap();
        s.reproject(&db).await.unwrap();
        let series = RecordSeriesKey::new(s.host_id, RecordTag::AiSession);
        let stale = mark(&db, &s).await;
        let to = Watermark {
            idx: 7,
            record_id: atuin_domain::record::RecordId(atuin_common::utils::uuid_v7()),
        };

        // An invalidation lands between reading the watermark and advancing it.
        let generation = db.projection_generation().await.unwrap();
        db.clear_reproject_watermarks().await.unwrap();
        assert!(!db.advance_reproject_watermark(&series, generation, stale, to).await.unwrap());
        // Even with no watermark to lose, the generation tells.
        assert!(!db.advance_reproject_watermark(&series, generation, None, to).await.unwrap());
        assert_eq!(mark(&db, &s).await, None, "the invalidation must stick");

        let generation = db.projection_generation().await.unwrap();
        assert!(db.advance_reproject_watermark(&series, generation, None, to).await.unwrap());
        assert_eq!(mark(&db, &s).await, Some(to));
    }

    /// An invalidation landing while a series is replayed, even one with no watermark yet (which
    /// the watermark row alone cannot tell), makes the reprojection start over rather than record
    /// as projected what the invalidation removed.
    #[rstest]
    #[tokio::test]
    async fn an_invalidation_mid_reproject_starts_it_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        let handle = sample_handle();
        push_range(&s, &handle, 0..6).await;
        let db = AiSessionDatabase::open(&path).await.unwrap();

        // Once source-4 is appended, an invalidation deletes a row already replayed (as
        // forgetting a host does) and clears the watermarks. It fires once: a replay of source-4
        // conflicts, and inserts nothing.
        let raw = atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        atuin_common::db::query(
            "CREATE TRIGGER invalidate AFTER INSERT ON messages WHEN NEW.source_id = 'source-4' \
             BEGIN DELETE FROM messages WHERE source_id = 'source-1'; DELETE FROM \
             reproject_watermark; UPDATE projection_state SET generation = generation + 1; END",
        )
        .execute(raw.pool())
        .await
        .unwrap();

        let stats = s.reproject(&db).await.unwrap();
        assert_eq!(stats.replayed, 12, "replayed twice: once invalidated, once through");
        let source_1 = crate::ai_session::SourceId::from("source-1".to_owned());
        assert!(db.contains_message(&handle, &source_1).await.unwrap(), "the replay restored it");
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(5));
    }

    /// A reprojection invalidated pass after pass gives up as incomplete, rather than report a
    /// sidecar that may be missing records as projected; the next one replays what it left.
    #[rstest]
    #[tokio::test]
    async fn a_reprojection_invalidated_every_pass_is_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        push_range(&s, &sample_handle(), 0..3).await;
        let db = AiSessionDatabase::open(&path).await.unwrap();

        // Every watermark move fails, as when an invalidation lands in the middle of each pass.
        let raw = atuin_common::db::sqlite::Sqlite::builder(path.as_os_str()).open().await.unwrap();
        atuin_common::db::query(
            "CREATE TRIGGER invalidate BEFORE INSERT ON reproject_watermark BEGIN SELECT \
             RAISE(IGNORE); END",
        )
        .execute(raw.pool())
        .await
        .unwrap();
        assert!(matches!(s.reproject(&db).await, Err(BuildError::Incomplete)));
        assert!(matches!(
            s.reproject_beside_capture(&db, |_| async {}).await,
            Err(BuildError::Incomplete)
        ));
        assert_eq!(mark(&db, &s).await, None);

        atuin_common::db::query("DROP TRIGGER invalidate").execute(raw.pool()).await.unwrap();
        s.reproject(&db).await.unwrap();
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(2));
    }

    /// Beside capture, a reprojection never deletes a row of this host, which capture dedups
    /// against: a series whose forgetting would (this host's own, or another's that added rows
    /// to this host's sessions) is left to the caller, and nothing is forgotten. Another host's
    /// series whose sessions hold no row of this host is forgotten there and then.
    #[rstest]
    #[tokio::test]
    async fn beside_capture_a_reprojection_never_forgets_this_hosts_rows() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        // `a` is this host.
        let [a, b, c] = <[_; 3]>::try_from(writers(&store, 3)).ok().unwrap();
        let (mine, shared, theirs) =
            (session_named("mine"), session_named("shared"), session_named("theirs"));
        push_range(&a, &mine, 0..2).await;
        // `b` captured `shared`, and `a` added a row to it.
        push_range(&b, &shared, 10..12).await;
        push_range(&a, &shared, 12..13).await;
        push_range(&c, &theirs, 20..22).await;
        let db = AiSessionDatabase::in_memory().await.unwrap();
        a.reproject(&db).await.unwrap();
        let delete_all_of = async |host: HostId| {
            for r in store.all_tagged(&RecordTag::AiSession).await.unwrap() {
                if r.host.id == host {
                    store.delete(r.id).await.unwrap();
                }
            }
        };

        // Host c's store is reset: its sessions hold no row of `a`, so it is forgotten.
        delete_all_of(c.host_id).await;
        push_range(&c, &session_named("again"), 30..31).await;
        a.reproject_beside_capture(&db, |_| async {}).await.unwrap();
        assert_eq!(count(&db, &theirs).await, None);
        assert_eq!(count(&db, &session_named("again")).await, Some(1));

        // Host b's: forgetting it would delete a's row in `shared`. It is skipped, and the other
        // series projected.
        delete_all_of(b.host_id).await;
        push_range(&b, &session_named("anew"), 40..41).await;
        push_range(&c, &session_named("again"), 31..32).await;
        let err = a.reproject_beside_capture(&db, |_| async {}).await.unwrap_err();
        assert!(matches!(err, BuildError::ForgetHeldOff(host) if host == b.host_id), "{err:?}");
        assert_eq!(count(&db, &shared).await, Some(3), "nothing was forgotten");
        assert_eq!(count(&db, &session_named("anew")).await, None);
        assert_eq!(count(&db, &session_named("again")).await, Some(2));
        // With capture held off, it is.
        a.reproject(&db).await.unwrap();
        assert_eq!(count(&db, &shared).await, Some(1), "a's row alone came back");

        // This host's own series rewritten under its watermark (reset, and pushed again).
        delete_all_of(a.host_id).await;
        push_range(&a, &mine, 0..2).await;
        let err = a.reproject_beside_capture(&db, |_| async {}).await.unwrap_err();
        assert!(matches!(err, BuildError::ForgetHeldOff(host) if host == a.host_id), "{err:?}");
        assert_eq!(count(&db, &mine).await, Some(2), "nothing was forgotten");
        assert_eq!(count(&db, &shared).await, Some(1));
        a.reproject(&db).await.unwrap();
        assert_eq!(count(&db, &mine).await, Some(2));
        assert_eq!(count(&db, &shared).await, None, "its row went with the old series");
    }

    /// Beside capture, the rows a reprojection appends are handed on once, as new: not again
    /// when a series found rewritten is forgotten and replayed.
    #[rstest]
    #[tokio::test]
    async fn beside_capture_rows_replayed_after_a_forget_are_not_new() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [a, c] = <[_; 2]>::try_from(writers(&store, 2)).ok().unwrap();
        let theirs = session_named("theirs");
        let db = AiSessionDatabase::in_memory().await.unwrap();
        let reproject = async || {
            let mut sent = Vec::new();
            let to = |rows: Vec<super::NewRow>| {
                sent.extend(rows.into_iter().map(|row| row.message.source_id));
                async {}
            };
            a.reproject_beside_capture(&db, to).await.unwrap();
            sent.len()
        };

        push_range(&c, &theirs, 0..2).await;
        assert_eq!(reproject().await, 2);
        assert_eq!(reproject().await, 0);

        // Host c's store is reset and pushed again: forgotten, then replayed.
        for r in store.all_tagged(&RecordTag::AiSession).await.unwrap() {
            store.delete(r.id).await.unwrap();
        }
        push_range(&c, &theirs, 0..2).await;
        assert_eq!(reproject().await, 0);
        assert_eq!(count(&db, &theirs).await, Some(2));

        push_range(&c, &theirs, 2..3).await;
        assert_eq!(reproject().await, 1);
    }

    /// Forgetting a host deletes its sessions whole, rows other hosts added included, so those
    /// hosts are replayed too and their rows come back.
    #[rstest]
    #[tokio::test]
    async fn forgetting_a_host_replays_the_hosts_that_added_to_its_sessions() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [a, b] = <[_; 2]>::try_from(writers(&store, 2)).ok().unwrap();
        let (shared, other) = (session_named("shared"), session_named("other"));
        // `a` captured `shared` (its first row), and `b` added a row to it later.
        push_range(&a, &shared, 0..3).await;
        push_range(&b, &shared, 10..11).await;
        push_range(&b, &other, 20..22).await;
        let db = AiSessionDatabase::in_memory().await.unwrap();
        a.reproject(&db).await.unwrap();
        assert_eq!(count(&db, &shared).await, Some(4));

        // Host a's store is reset and starts over elsewhere.
        for r in store.all_tagged(&RecordTag::AiSession).await.unwrap() {
            if r.host.id == a.host_id {
                store.delete(r.id).await.unwrap();
            }
        }
        push_range(&a, &session_named("new"), 0..1).await;
        a.reproject(&db).await.unwrap();

        // `shared` went with host a, and came back with b's row alone.
        assert_eq!(count(&db, &shared).await, Some(1));
        let row = crate::ai_session::SourceId::from("source-10".to_owned());
        assert!(db.contains_message(&shared, &row).await.unwrap());
        assert_eq!(count(&db, &other).await, Some(2));
        assert_eq!(mark(&db, &b).await.map(|m| m.idx), Some(2));
    }

    /// Forgetting a host takes its rows out of the sessions other hosts captured too, and what
    /// they made of those sessions: once replayed, a session `a` started and `b` continued holds
    /// `a`'s rows alone, counted, timed, titled and searchable as `a` left it.
    #[rstest]
    #[tokio::test]
    async fn forgetting_a_host_removes_its_rows_from_other_hosts_sessions() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [a, b] = <[_; 2]>::try_from(writers(&store, 2)).ok().unwrap();
        let shared = session_named("shared");
        for i in 0..2 {
            let mut m = message_in(&shared, i, &format!("alpha words {i}"));
            m.session_title = Some("alpha title".to_owned());
            a.push(&m).await.unwrap();
        }
        let mut continued = message_in(&shared, 10, "bravo words");
        continued.session_title = Some("bravo title".to_owned());
        continued.usage = Some(atuin_common::harnesstools::session::Usage {
            output: Some(7),
            ..Default::default()
        });
        b.push(&continued).await.unwrap();
        let db = AiSessionDatabase::in_memory().await.unwrap();
        a.reproject(&db).await.unwrap();
        let before = db.get_session(&shared).await.unwrap().unwrap();
        assert_eq!((before.message_count, before.title.as_deref()), (3, Some("bravo title")));

        // Host b's store is reset and starts over elsewhere.
        for r in store.all_tagged(&RecordTag::AiSession).await.unwrap() {
            if r.host.id == b.host_id {
                store.delete(r.id).await.unwrap();
            }
        }
        push_range(&b, &session_named("new"), 0..1).await;
        a.reproject(&db).await.unwrap();

        let after = db.get_session(&shared).await.unwrap().unwrap();
        assert_eq!(after.message_count, 2);
        assert_eq!(after.title.as_deref(), Some("alpha title"));
        assert_eq!(after.updated_at, Timestamp::UNIX_EPOCH + jiff::SignedDuration::from_secs(1));
        assert_eq!(after.usage.output.unwrap_or(0), 0, "b's call went with its row");
        assert_eq!(after.host, Some(a.host_id));
        let bravo = crate::ai_session::SourceId::from("source-10".to_owned());
        assert!(!db.contains_message(&shared, &bravo).await.unwrap());
        let search = |query: &'static str| {
            let db = db.clone();
            async move {
                let matches = db.search(
                    crate::ai_session::SearchTerms::All(vec![query.to_owned()]),
                    &crate::ai_session::SessionFilter::default(),
                    0,
                );
                futures::TryStreamExt::try_collect::<Vec<_>>(matches).await.unwrap().len()
            }
        };
        assert_eq!(search("bravo").await, 0, "b's row left the index");
        assert_eq!(search("alpha").await, 1);
        assert_eq!(mark(&db, &a).await.map(|m| m.idx), Some(1));
    }

    #[rstest]
    #[tokio::test]
    async fn an_unknown_record_kind_holds_the_watermark_below_it() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        let handle = sample_handle();
        push_range(&s, &handle, 0..1).await;
        // A record a newer build wrote, of a kind this one cannot project.
        let record = Record::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .host(Host::new(s.host_id))
            .version(AiSessionRecord::VERSION)
            .tag(RecordTag::AiSession)
            .idx(1)
            .data(DecryptedData(vec![99]))
            .build();
        store.push(&record.encrypt(&key())).await.unwrap();
        push_range(&s, &handle, 1..3).await;

        let db = AiSessionDatabase::in_memory().await.unwrap();
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 4);
        assert_eq!(count(&db, &handle).await, Some(3), "later records still project");
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(0));
        // Retried until a build understands it.
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 3);
    }

    /// A record of `s`'s series at `idx`, as sync stores one it downloaded.
    async fn push_at(store: &SqliteStore, s: &AiSessionStore, idx: u64, msg: &Message) {
        let record = Record::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .host(Host::new(s.host_id))
            .version(AiSessionRecord::VERSION)
            .tag(RecordTag::AiSession)
            .idx(idx)
            .data(DecryptedData(AiSessionRecord::Message(msg.clone()).serialize()))
            .build();
        store.push(&record.encrypt(&key())).await.unwrap();
    }

    /// A hole in a series (a record not downloaded yet) holds the watermark below it, so the
    /// record is replayed once it arrives; the records past it project meanwhile.
    #[rstest]
    #[tokio::test]
    async fn a_hole_in_a_series_holds_the_watermark_below_it() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        let handle = sample_handle();
        for idx in [0, 1, 3] {
            push_at(&store, &s, idx, &message_in(&handle, idx.cast_signed(), "text")).await;
        }

        let db = AiSessionDatabase::in_memory().await.unwrap();
        s.reproject(&db).await.unwrap();
        assert_eq!(count(&db, &handle).await, Some(3), "records past the hole still project");
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(1));

        push_at(&store, &s, 2, &message_in(&handle, 2, "text")).await;
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 2);
        assert_eq!(count(&db, &handle).await, Some(4), "the late record is replayed");
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(3));
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 0);
    }

    /// A series whose first records are missing holds its watermark at nothing.
    #[rstest]
    #[tokio::test]
    async fn a_hole_at_the_start_of_a_series_holds_the_watermark() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        let handle = sample_handle();
        push_at(&store, &s, 1, &message_in(&handle, 1, "text")).await;

        let db = AiSessionDatabase::in_memory().await.unwrap();
        s.reproject(&db).await.unwrap();
        assert_eq!(mark(&db, &s).await, None);
        push_at(&store, &s, 0, &message_in(&handle, 0, "text")).await;
        s.reproject(&db).await.unwrap();
        assert_eq!(count(&db, &handle).await, Some(2));
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(1));
    }

    /// This host's series is replayed under capture's lock, other hosts' without it.
    #[rstest]
    #[tokio::test]
    async fn reproject_takes_the_capture_lock_for_this_hosts_records() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [local, remote] = <[_; 2]>::try_from(writers(&store, 2)).ok().unwrap();
        let (mine, theirs) = (session_named("mine"), session_named("theirs"));
        push_range(&remote, &theirs, 0..3).await;
        let db = AiSessionDatabase::in_memory().await.unwrap();

        let capture = db.lock_local_projection().await;
        let short = std::time::Duration::from_millis(200);
        // Only other hosts' records: nothing waits on capture.
        tokio::time::timeout(short, local.reproject(&db)).await.unwrap().unwrap();
        assert_eq!(count(&db, &theirs).await, Some(3));

        // This host's own records (say, synced back after a reinstall) wait for capture.
        push_range(&local, &mine, 0..2).await;
        assert!(tokio::time::timeout(short, local.reproject(&db)).await.is_err());
        drop(capture);
        local.reproject(&db).await.unwrap();
        assert_eq!(count(&db, &mine).await, Some(2));
        assert_eq!(mark(&db, &local).await.map(|m| m.idx), Some(1));
    }

    /// A record this key cannot decrypt (a daemon still holding the key from before `atuin
    /// login` re-encrypted the store) holds the watermark below it until the right key projects
    /// it, and a change of key replays everything.
    #[rstest]
    #[tokio::test]
    async fn a_record_the_key_cannot_decrypt_holds_the_watermark_below_it() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let host = hid();
        let with = |key: Key| {
            AiSessionStore::builder().store(store.clone()).host_id(host).key(key).build()
        };
        let (stale, current) = (with(key()), with(Key::from([1u8; 32])));
        let handle = sample_handle();
        push_range(&stale, &handle, 0..2).await;
        push_range(&current, &handle, 2..4).await;
        push_range(&stale, &handle, 4..5).await;

        let db = AiSessionDatabase::in_memory().await.unwrap();
        assert_eq!(stale.reproject(&db).await.unwrap().replayed, 5);
        assert_eq!(count(&db, &handle).await, Some(3), "what it can read still projects");
        assert_eq!(mark(&db, &stale).await.map(|m| m.idx), Some(1), "held below idx 2");
        // Held, so retried.
        assert_eq!(stale.reproject(&db).await.unwrap().replayed, 3);

        // The right key (after a restart): the key changed, so everything is replayed with it.
        assert_eq!(current.reproject(&db).await.unwrap().replayed, 5);
        assert_eq!(count(&db, &handle).await, Some(5));
        assert_eq!(current.reproject(&db).await.unwrap().replayed, 5, "idx 0, 1 and 4 hold it");
    }

    /// A record that decrypts, so is exactly what its writer wrote, but does not decode is
    /// passed over: no retry would read it.
    #[rstest]
    #[tokio::test]
    async fn an_authentic_but_undecodable_record_is_skipped() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        let handle = sample_handle();
        push_range(&s, &handle, 0..1).await;
        let record = Record::builder()
            .id(RecordId(atuin_common::utils::uuid_v7()))
            .host(Host::new(s.host_id))
            .version(RecordVersion::V1)
            .tag(RecordTag::AiSession)
            .idx(1)
            // A message kind, then a msgpack byte that is never valid.
            .data(DecryptedData(vec![0, 0xc1]))
            .build();
        store.push(&record.encrypt(&key())).await.unwrap();
        push_range(&s, &handle, 1..3).await;

        let db = AiSessionDatabase::in_memory().await.unwrap();
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 4);
        assert_eq!(count(&db, &handle).await, Some(3));
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(3));
    }

    /// A v0 record (from before records stored the session's id) is passed over, not held: it
    /// would hold the watermark forever. It is passed over unread, so even one this key can't
    /// decrypt (which would otherwise be held) is.
    #[rstest]
    #[tokio::test]
    async fn a_v0_record_is_skipped(#[values(key(), Key::from([1u8; 32]))] written_with: Key) {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        let handle = sample_handle();
        push_range(&s, &handle, 0..1).await;
        let msg = message_in(&session_named("v0"), 1, "text");
        let record = Record::builder()
            .id(msg.id)
            .host(Host::new(s.host_id))
            .version(RecordVersion::V0)
            .tag(RecordTag::AiSession)
            .idx(1)
            .data(DecryptedData(AiSessionRecord::Message(msg).serialize()))
            .build();
        store.push(&record.encrypt(&written_with)).await.unwrap();
        push_range(&s, &handle, 1..3).await;

        let db = AiSessionDatabase::in_memory().await.unwrap();
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 4);
        assert_eq!(count(&db, &handle).await, Some(3));
        assert_eq!(count(&db, &session_named("v0")).await, None);
        assert_eq!(mark(&db, &s).await.map(|m| m.idx), Some(3));
        assert_eq!(s.reproject(&db).await.unwrap().replayed, 0);
    }

    /// `load` answers each id, in the order asked, with what the store holds of it.
    #[rstest]
    #[tokio::test]
    async fn load_sorts_records_into_message_missing_held_and_skipped() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        let handle = sample_handle();
        let readable = message_in(&handle, 0, "text");
        s.push(&readable).await.unwrap();
        let held = message_in(&handle, 1, "text");
        AiSessionStore::builder()
            .store(store.clone())
            .host_id(s.host_id)
            .key(Key::from([1u8; 32]))
            .build()
            .push(&held)
            .await
            .unwrap();
        let undecodable = RecordId(atuin_common::utils::uuid_v7());
        let record = Record::builder()
            .id(undecodable)
            .host(Host::new(s.host_id))
            .version(RecordVersion::V1)
            .tag(RecordTag::AiSession)
            .idx(2)
            // A message kind, then a msgpack byte that is never valid.
            .data(DecryptedData(vec![0, 0xc1]))
            .build();
        store.push(&record.encrypt(&key())).await.unwrap();
        let missing = RecordId(atuin_common::utils::uuid_v7());

        let loaded = s.load(&[held.id, missing, readable.id, undecodable]).await.unwrap();

        let stored = Message {
            host: Some(s.host_id),
            ..readable.clone()
        };
        assert_eq!(loaded, [
            (held.id, Loaded::Held),
            (missing, Loaded::Missing),
            (readable.id, Loaded::Message(Box::new(stored))),
            (undecodable, Loaded::Skipped),
        ]);
    }

    #[rstest]
    #[tokio::test]
    async fn page_stops_at_the_end_of_its_range() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let [s] = <[_; 1]>::try_from(writers(&store, 1)).ok().unwrap();
        let msgs: Vec<_> = (0..5).map(|i| message_in(&sample_handle(), i, "text")).collect();
        for msg in &msgs {
            s.push(msg).await.unwrap();
        }
        let series = RecordSeriesKey::new(s.host_id, RecordTag::AiSession);

        let page = s.page(&series, 1..3, 10).await.unwrap();

        let read: Vec<_> = page.into_iter().map(|(idx, id, _)| (idx, id)).collect();
        assert_eq!(read, [(1, msgs[1].id), (2, msgs[2].id)]);
    }

    /// A reproject takes each row's host from its record's envelope, which the body never
    /// carries.
    #[rstest]
    #[tokio::test]
    async fn build_records_the_host_each_record_came_from() {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let host = hid();
        let s = AiSessionStore::builder().store(store).host_id(host).key(key()).build();
        for m in ordered_messages(&sample_handle()) {
            s.push(&m).await.unwrap();
        }

        let db = AiSessionDatabase::in_memory().await.unwrap();
        s.build(&db).await.unwrap();

        let sess = db.get_session(&sample_handle()).await.unwrap().unwrap();
        assert_eq!(sess.host, Some(host));
        let rows: Vec<_> =
            futures::TryStreamExt::try_collect(db.messages(&sample_handle())).await.unwrap();
        assert!(rows.iter().all(|m| m.host == Some(host)));
    }

    /// A session is on the host of its earliest row, however its rows arrive: live, in order,
    /// or in a full replay, which takes one host's series at a time in host-id order.
    #[rstest]
    #[case::started_on_the_lower_host(true)]
    #[case::started_on_the_higher_host(false)]
    #[tokio::test]
    async fn a_session_is_on_the_host_of_its_earliest_row(#[case] started_low: bool) {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let low = HostId(uuid::Uuid::from_u128(1));
        let high = HostId(uuid::Uuid::from_u128(u128::MAX));
        let (first, then) = if started_low {
            (low, high)
        } else {
            (high, low)
        };
        let writer =
            |host| AiSessionStore::builder().store(store.clone()).host_id(host).key(key()).build();
        let (first_writer, then_writer) = (writer(first), writer(then));
        let session = session_named("spans-hosts");

        let live = AiSessionDatabase::in_memory().await.unwrap();
        // Rows projected before hosts were tracked, which a replay backfills.
        let hostless = AiSessionDatabase::in_memory().await.unwrap();
        for (host, s, range) in [(first, &first_writer, 0..3), (then, &then_writer, 3..6)] {
            for i in range {
                let msg = message_in(&session, i, &format!("message {i}"));
                s.push(&msg).await.unwrap();
                hostless.append(&msg).await.unwrap();
                live.append(&Message {
                    host: Some(host),
                    ..msg
                })
                .await
                .unwrap();
            }
        }
        assert_eq!(live.get_session(&session).await.unwrap().unwrap().host, Some(first));
        first_writer.reproject(&hostless).await.unwrap();
        assert_eq!(hostless.get_session(&session).await.unwrap().unwrap().host, Some(first));

        let replayed = AiSessionDatabase::in_memory().await.unwrap();
        first_writer.build(&replayed).await.unwrap();
        let sess = replayed.get_session(&session).await.unwrap().unwrap();
        assert_eq!((sess.host, sess.message_count), (Some(first), 6));

        // Forgetting the host that only continued it takes it whole, to be replayed from the
        // hosts with rows in it, and it comes back as it was.
        assert!(replayed.forget_host(then).await.unwrap(), "the first host is replayed too");
        assert!(replayed.get_session(&session).await.unwrap().is_none());
        first_writer.reproject(&replayed).await.unwrap();
        let sess = replayed.get_session(&session).await.unwrap().unwrap();
        assert_eq!((sess.host, sess.message_count), (Some(first), 6));
    }
}
