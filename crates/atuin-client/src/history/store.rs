use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::num::NonZeroUsize;
use std::time::Duration;

use atuin_common::encryption::paseto_v4;
use atuin_common::futures::stream::chunk_by_bounded;
use atuin_common::rmp::decode::Bytes;
use atuin_common::userio;
use atuin_domain::record::{
    DecryptedData, Host, HostId, Record, RecordId, RecordIdx, RecordSeriesKey, RecordTag,
    RecordVersion,
};
use easy_cast::Conv;
use eyre::{Result, bail, eyre};
use futures::{Stream, StreamExt, stream};
use indicatif::{ProgressBar, ProgressState, ProgressStyle};
use tracing::instrument;
use tracing_futures::Instrument;

use super::{History, HistoryId, Version};
use crate::database::{DeletedLiveRows, Sqlite, query_context};
use crate::record::decode::decode_parallel;
use crate::record::sqlite_store::SqliteStore;
use crate::settings::Settings;

#[derive(Debug, Clone)]
pub struct HistoryStore {
    pub store: SqliteStore,
    pub host_id: HostId,
    pub encryption_key: paseto_v4::Key,
}

#[derive(Debug, Eq, PartialEq, Clone, strum_macros::EnumDiscriminants)]
#[strum_discriminants(name(HistoryRecordKind))]
#[allow(
    clippy::large_enum_variant,
    reason = "`Create` records are much more common than `Delete` records; wrapping in a `Box`
        would use more memory overall"
)]
pub enum HistoryRecord {
    Create(History),   // Create a history record
    Delete(HistoryId), // Delete a history record, identified by ID
}

impl HistoryRecord {
    /// Serialize a history record, returning DecryptedData
    /// The record will be of a certain type
    /// We map those like so:
    ///
    /// HistoryRecord::Create -> 0
    /// HistoryRecord::Delete-> 1
    ///
    /// This numeric identifier is then written as the first byte to the buffer. For history, we
    /// append the serialized history right afterwards, to avoid having to handle serialization
    /// twice.
    ///
    /// Deletion simply refers to the history by ID
    pub fn serialize(&self) -> Result<DecryptedData> {
        // probably don't actually need to use rmp here, but if we ever need to extend it, it's a
        // nice wrapper around raw byte stuff
        use atuin_common::rmp::encode;

        let mut output = vec![];

        match self {
            Self::Create(history) => {
                // 0 -> a history create
                encode::write_u8(&mut output, 0)?;

                let bytes = history.encode_record()?;

                encode::write_bin(&mut output, &bytes.0)?;
            }
            Self::Delete(id) => {
                // 1 -> a history delete
                encode::write_u8(&mut output, 1)?;
                encode::write_str(&mut output, &id.0.as_simple().to_string())?;
            }
        };

        Ok(DecryptedData(output))
    }

    pub fn deserialize(bytes: &DecryptedData, version: &str) -> Result<Self> {
        use atuin_common::rmp::decode;

        fn error_report<E: std::fmt::Debug>(err: E) -> eyre::Report {
            eyre!("{err:?}")
        }

        let mut bytes = Bytes::new(&bytes.0);

        let record_type = decode::read_u8(&mut bytes).map_err(error_report)?;

        match record_type {
            // 0 -> HistoryRecord::Create
            0 => {
                // not super useful to us atm, but perhaps in the future
                // written by write_bin above
                let _ = decode::read_bin_len(&mut bytes).map_err(error_report)?;

                let record = History::decode_record(bytes.remaining_slice(), version)
                    .map_err(error_report)?;

                Ok(Self::Create(record))
            }

            // 1 -> HistoryRecord::Delete
            1 => {
                let bytes = bytes.remaining_slice();
                let (id, bytes) = decode::read_str_from_slice(bytes).map_err(error_report)?;

                if !bytes.is_empty() {
                    bail!(
                        "trailing bytes decoding HistoryRecord::Delete - malformed? got {bytes:?}"
                    );
                }

                Ok(Self::Delete(id.parse()?))
            }

            n => {
                bail!("unknown HistoryRecord type {n}");
            }
        }
    }

    /// Decrypt `record` with `key`, and deserialize it.
    fn decode(record: &Record<paseto_v4::EncryptedData>, key: &paseto_v4::Key) -> Result<Self> {
        let version = &record.version;
        if Version::from_name(version.as_str()).is_none() {
            bail!("unknown history version {version:?}");
        }
        Self::deserialize(&record.decrypt(key)?.data, version.as_str())
    }
}

/// The most entries that `incremental_build` puts into a single `save_bulk`/`delete_rows`
/// transaction. `incremental_build` holds at most one such chunk and one [`READ_PAGE`] in memory.
const BUILD_BATCH_SIZE: NonZeroUsize = NonZeroUsize::new(5000).unwrap();

/// Records appended to the store per transaction by [`HistoryStore::push_records`]. Each chunk is
/// encrypted before its write lock is taken, so this bounds both how long a concurrent writer can
/// wait on the lock and how much work a lost race throws away.
const APPEND_BATCH_SIZE: usize = 1000;

/// Below this many records, [`encrypt_records`] encrypts inline rather than fanning out.
const PARALLEL_ENCRYPT_MIN: usize = 64;

/// Encrypt `records`, in order, spread across the blocking pool. Every record gets its own content
/// key and key wrap, so encrypting a large batch one record at a time is CPU-bound on a single
/// core: it was most of the time a 200k-entry delete spent writing tombstones.
async fn encrypt_records(
    records: Vec<Record<DecryptedData>>,
    key: &paseto_v4::Key,
) -> Result<Vec<Record<paseto_v4::EncryptedData>>> {
    if records.len() < PARALLEL_ENCRYPT_MIN {
        return Ok(records.iter().map(|record| record.encrypt(key)).collect());
    }

    let tasks = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
    let per_task = records.len().div_ceil(tasks);
    let mut records = records.into_iter();
    let mut handles = Vec::with_capacity(tasks);
    loop {
        let part: Vec<_> = records.by_ref().take(per_task).collect();
        if part.is_empty() {
            break;
        }
        let key = key.clone();
        handles.push(tokio::task::spawn_blocking(move || {
            part.iter().map(|record| record.encrypt(&key)).collect::<Vec<_>>()
        }));
    }

    let mut encrypted = Vec::with_capacity(per_task * handles.len());
    for handle in handles {
        encrypted.extend(handle.await?);
    }
    Ok(encrypted)
}

/// How many records `incremental_build` reads from the record store with one query.
const READ_PAGE: usize = 1000;

/// A chunk of records to apply to the history database. [`HistoryStore::incremental_build`] yields
/// these chunks.
///
/// The database sees nothing until the chunk is committed.
#[must_use = "a chunk does nothing until it's committed"]
pub enum BuildChunk<'a> {
    /// History entries to save.
    Create(CreateChunk<'a>),
    /// History entries to delete.
    Delete(DeleteChunk<'a>),
}

/// History entries to save to the history database. See [`BuildChunk`].
pub struct CreateChunk<'a> {
    database: &'a Sqlite,
    histories: Vec<History>,
}

impl CreateChunk<'_> {
    /// The entries to save.
    #[must_use]
    pub fn histories(&self) -> &[History] {
        &self.histories
    }

    /// Drop the entries whose ids already have a row in the history database. That includes
    /// tombstones from older versions.
    ///
    /// Committing such an entry does nothing, because the save skips ids that already have a row.
    /// Call this before the entries are registered with the search index. Otherwise the index
    /// would add an entry that the database doesn't hold as a new live row.
    pub async fn skip_existing(&mut self) -> Result<()> {
        // A named function instead of a closure keeps the future `Send` for every lifetime.
        fn id(history: &History) -> HistoryId {
            history.id
        }
        let existing = self.database.existing_ids(self.histories.iter().map(id)).await?;
        if !existing.is_empty() {
            self.histories.retain(|h| !existing.contains(&h.id));
        }
        Ok(())
    }

    /// Save the entries to the history database in one transaction.
    pub async fn commit(&self) -> Result<()> {
        Ok(self.database.save_bulk(&self.histories).await?)
    }
}

/// History entries to delete from the history database. See [`BuildChunk`].
pub struct DeleteChunk<'a> {
    database: &'a Sqlite,
    ids: Vec<HistoryId>,
}

impl DeleteChunk<'_> {
    /// Delete the entries from the history database in one transaction.
    ///
    /// Returns the live entries that were deleted. A missing row is not a live entry, and neither
    /// is a tombstone from an older version.
    pub async fn commit(&self) -> Result<DeletedLiveRows> {
        Ok(self.database.delete_rows(self.ids.iter().copied()).await?)
    }
}

impl HistoryStore {
    #[must_use]
    pub fn new(store: SqliteStore, host_id: HostId, encryption_key: paseto_v4::Key) -> Self {
        Self {
            store,
            host_id,
            encryption_key,
        }
    }

    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    async fn push_record(&self, record: HistoryRecord) -> Result<(RecordId, RecordIdx)> {
        let bytes = record.serialize()?;
        let series = RecordSeriesKey::new(self.host_id, RecordTag::History);

        // Allocate the append index optimistically: read `last().idx + 1`, then try to claim it.
        // Concurrent writers may read the same tail and compute the same idx. `push_unique` reports
        // `false` when a racer already took the slot, and we recompute and retry.
        loop {
            let idx = self.store.last(&series).await?.map_or(0, |p| p.idx + 1);

            let record = Record::builder()
                .host(Host::new(self.host_id))
                .version(RecordVersion::from(Version::LATEST.name()))
                .tag(RecordTag::History)
                .idx(idx)
                .data(bytes.clone())
                .build();

            let id = record.id;

            if self.store.push_unique(&record.encrypt(&self.encryption_key)).await? {
                return Ok((id, idx));
            }
        }
    }

    /// Append `records` to this host's history series and return their record ids, in order.
    ///
    /// Records go in as chunks of [`APPEND_BATCH_SIZE`], each atomic. Indices are claimed
    /// optimistically like [`Self::push_record`]: a chunk is stamped from the current tail, and if
    /// another writer took a slot in the meantime only that chunk is re-stamped from the new tail
    /// and retried. Fresh record ids are built on every attempt, which
    /// [`SqliteStore::push_batch_unique`] relies on.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id, count = records.len()), err)]
    async fn push_records(&self, records: &[HistoryRecord]) -> Result<Vec<RecordId>> {
        let series = RecordSeriesKey::new(self.host_id, RecordTag::History);
        let payloads = records.iter().map(HistoryRecord::serialize).collect::<Result<Vec<_>>>()?;
        let mut ids = Vec::with_capacity(payloads.len());

        for chunk in payloads.chunks(APPEND_BATCH_SIZE) {
            loop {
                let idx = self.store.last(&series).await?.map_or(0, |p| p.idx + 1);

                let unencrypted: Vec<_> = chunk
                    .iter()
                    .enumerate()
                    .map(|(n, bytes)| {
                        Record::builder()
                            .host(Host::new(self.host_id))
                            .version(RecordVersion::from(Version::LATEST.name()))
                            .tag(RecordTag::History)
                            .idx(idx + u64::conv(n))
                            .data(bytes.clone())
                            .build()
                    })
                    .collect();
                let encrypted = encrypt_records(unencrypted, &self.encryption_key).await?;

                if self.store.push_batch_unique(encrypted.iter()).await? {
                    ids.extend(encrypted.into_iter().map(|r| r.id));
                    break;
                }
            }
        }

        Ok(ids)
    }

    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    async fn push_batch(&self, records: impl Iterator<Item = HistoryRecord>) -> Result<()> {
        self.push_records(&records.collect::<Vec<_>>()).await?;

        Ok(())
    }

    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id, id = ?id), err)]
    pub async fn delete(&self, id: HistoryId) -> Result<(RecordId, RecordIdx)> {
        let record = HistoryRecord::Delete(id);

        self.push_record(record).await
    }

    /// Delete a batch of history entries via the record store. Returns the record IDs so the
    /// caller can run incremental_build when ready.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn delete_batch(
        &self,
        ids: impl IntoIterator<Item = HistoryId>,
    ) -> Result<Vec<RecordId>> {
        let records: Vec<_> = ids.into_iter().map(HistoryRecord::Delete).collect();
        if records.is_empty() {
            return Ok(Vec::new());
        }

        self.push_records(&records).await
    }

    /// [`Self::delete_batch`] for whole entries.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn delete_entries(
        &self,
        entries: impl IntoIterator<Item = History>,
    ) -> Result<Vec<RecordId>> {
        self.delete_batch(entries.into_iter().map(|entry| entry.id)).await
    }

    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn push(&self, history: History) -> Result<(RecordId, RecordIdx)> {
        // TODO(ellie): move the history store to its own file
        // it's tiny rn so fine as is
        let record = HistoryRecord::Create(history);

        self.push_record(record).await
    }

    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn history(&self) -> Result<Vec<HistoryRecord>> {
        // Atm this loads all history into memory
        // Not ideal as that is potentially quite a lot, although history will be small.
        let records = self.store.all_tagged(&RecordTag::History).await?;
        let mut ret = Vec::with_capacity(records.len());
        let mut skipped = 0;

        for record in records {
            // A record we can't decrypt or decode must not block the rest of the store -
            // skip it, and load everything else.
            match HistoryRecord::decode(&record, &self.encryption_key) {
                Ok(hist) => ret.push(hist),
                Err(e) => {
                    warn!("failed to decode history record {}, skipping: {e}", record.id.0);
                    skipped += 1;
                }
            }
        }

        if skipped > 0 {
            userio::log::warn!("history-records-skipped", skipped = skipped);
        }

        Ok(ret)
    }

    /// This function builds the history database from the current history record state.
    ///
    /// Invariants:
    ///   - I1: Records which have been created and then subsequently deleted via a delete record
    ///         will *not* be committed to the history store, at any point during the operation of
    ///         this function.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn build(&self, database: &Sqlite) -> Result<()> {
        // I'd like to change how we rebuild and not couple this with the database, but need to
        // consider the structure more deeply. This will be easy to change.

        // TODO(ellie): page or iterate this
        let history = self.history().await?;

        // In theory we could flatten this here
        // The current issue is that the database may have history in it already, from the old sync
        // This didn't actually delete old history
        // If we're sure we have a DB only maintained by the new store, we can flatten
        // create/delete before we even get to sqlite
        let mut creates = Vec::new();
        let mut deletes = Vec::new();

        for i in history {
            match i {
                HistoryRecord::Create(h) => {
                    creates.push(h);
                }
                HistoryRecord::Delete(id) => {
                    deletes.push(id);
                }
            }
        }

        // Upholds I1.
        //
        // TODO(markovejnovic): Make this an iterator. The extra allocation is not useful.
        let deleted: HashSet<HistoryId> = deletes.iter().copied().collect();
        creates.retain(|h| !deleted.contains(&h.id));

        database.save_bulk(&creates).await?;
        database.delete_rows(deletes).await?;
        database.analyze_history().await;

        Ok(())
    }

    /// Decode records into chunks to apply to the history database. The chunks come in record
    /// order.
    ///
    /// Nothing is written until a chunk is [committed](BuildChunk). Commit each chunk before you
    /// pull the next one. That way the database sees the chunks in record order. Records that can't
    /// be decoded are skipped. [`Self::build_all`] commits each chunk as it goes.
    pub fn incremental_build<'a>(
        &'a self,
        database: &'a Sqlite,
        ids: &'a [RecordId],
    ) -> impl Stream<Item = BuildChunk<'a>> + 'a {
        // Group the pages under one span so the whole decode shows as a single unit (each
        // `decode_page` nests under it).
        let records = stream::iter(ids.chunks(READ_PAGE))
            .then(move |page| self.decode_page(page))
            .flat_map(stream::iter)
            .boxed()
            .instrument(tracing::trace_span!("decode_records", count = ids.len()));

        // Group adjacent records of the same kind so each kind lands in its own bulk transaction,
        // while the database still sees them in record order.
        chunk_by_bounded(records, BUILD_BATCH_SIZE, |record| HistoryRecordKind::from(record)).map(
            move |(kind, chunk)| {
                // TODO(ATU-594): unwrapping the chunk into a typed `Vec` reallocates what
                // `chunk_by_bounded` already collected.
                match kind {
                    HistoryRecordKind::Create => BuildChunk::Create(CreateChunk {
                        database,
                        histories: chunk
                            .into_iter()
                            .map(|record| match record {
                                HistoryRecord::Create(h) => h,
                                HistoryRecord::Delete(_) => unreachable!(),
                            })
                            .collect(),
                    }),
                    HistoryRecordKind::Delete => BuildChunk::Delete(DeleteChunk {
                        database,
                        ids: chunk
                            .into_iter()
                            .map(|record| match record {
                                HistoryRecord::Delete(id) => id,
                                HistoryRecord::Create(_) => unreachable!(),
                            })
                            .collect(),
                    }),
                }
            },
        )
    }

    /// Read and decode the records of `ids`, in the order of `ids`.
    ///
    /// Records that are missing, aren't history, or can't be decoded are skipped.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id, count = ids.len()))]
    async fn decode_page(&self, ids: &[RecordId]) -> Vec<HistoryRecord> {
        let stored = self.store.get_many(ids).await.unwrap_or_else(|e| {
            warn!("failed to read {} history records at once, reading each alone: {e}", ids.len());
            Vec::new()
        });
        let mut stored: HashMap<_, _> = stored.into_iter().map(|r| (r.id, r)).collect();

        let mut records = Vec::with_capacity(ids.len());
        for id in ids {
            let record = match stored.remove(id) {
                Some(record) => record,
                // The id is missing or a duplicate, or the query for the page failed. A single
                // unreadable row fails that query. The next sync won't return these ids again, so
                // a record that is skipped here stays out of the history database until a full
                // rebuild.
                None => match self.store.get(*id).await {
                    Ok(record) => record,
                    // `get` logs the error.
                    Err(_) => continue,
                },
            };
            if record.tag == RecordTag::History {
                records.push(record);
            }
        }

        let key = self.encryption_key.clone();
        decode_parallel(records, move |record| (record.id, HistoryRecord::decode(&record, &key)))
            .await
            .into_iter()
            .filter_map(|(id, decoded)| {
                decoded
                    .inspect_err(|e| {
                        warn!("failed to decode history record {}, skipping: {e}", id.0);
                    })
                    .ok()
            })
            .collect()
    }

    /// Apply records to the history database. Each chunk of [`Self::incremental_build`] is
    /// committed as it goes.
    ///
    /// Some callers need the created entries. For example, the daemon indexes them. Those callers
    /// should commit the chunks themselves.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id, n_ids = ids.len()), err)]
    pub async fn build_all(&self, database: &Sqlite, ids: &[RecordId]) -> Result<()> {
        let mut chunks = std::pin::pin!(self.incremental_build(database, ids));
        while let Some(chunk) = chunks.next().await {
            match chunk {
                BuildChunk::Create(chunk) => chunk.commit().await?,
                BuildChunk::Delete(chunk) => {
                    chunk.commit().await?;
                }
            }
        }
        Ok(())
    }

    /// Get a list of history IDs that exist in the store
    /// Note: This currently involves loading all history into memory. This is not going to be a
    /// large amount in absolute terms, but do not all it in a hot loop.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn history_ids(&self) -> Result<HashSet<HistoryId>> {
        let history = self.history().await?;

        let ret = HashSet::from_iter(history.iter().map(|h| match h {
            HistoryRecord::Create(h) => h.id,
            HistoryRecord::Delete(id) => *id,
        }));

        Ok(ret)
    }

    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id), err)]
    pub async fn init_store(&self, db: &Sqlite, settings: &Settings) -> Result<()> {
        let pb = ProgressBar::new_spinner();
        pb.set_style(
            ProgressStyle::with_template("{spinner:.blue} {msg}")
                .unwrap()
                .with_key("eta", |state: &ProgressState, w: &mut dyn Write| {
                    write!(w, "{:.1}s", state.eta().as_secs_f64()).unwrap();
                })
                .progress_chars("#>-"),
        );
        pb.enable_steady_tick(Duration::from_millis(500));

        pb.set_message("Fetching history from old database");

        // The list is unfiltered, so this needs no shell session: `atuin sync` straight after an
        // import, before the shell loads Atuin, has to work.
        let context = query_context(settings).await?;
        let history = db.list([], &context, None, false, true, None).await?;

        pb.set_message("Fetching history already in store");
        let store_ids = self.history_ids().await?;

        pb.set_message("Converting old history to new store");
        let mut records = Vec::new();

        for i in history {
            debug!("loaded {}", i.id);

            if store_ids.contains(&i.id) {
                debug!("skipping {} - already exists", i.id);
                continue;
            }

            if i.deleted_at.is_some() {
                records.push(HistoryRecord::Delete(i.id));
            } else {
                records.push(HistoryRecord::Create(i));
            }
        }

        pb.set_message("Writing to db");

        if !records.is_empty() {
            self.push_batch(records.into_iter()).await?;
        }

        pb.finish_with_message("Import complete");

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use atuin_common::db;
    use atuin_common::test_utils::capture_logs;
    use atuin_domain::record::{
        CmdOrigin, DecryptedData, Host, HostId, Record, RecordId, RecordSeriesKey, RecordTag,
        RecordVersion,
    };
    use easy_cast::Conv;
    use futures::{StreamExt, stream};
    use itertools::Itertools as _;
    use jiff::SignedDuration;
    use proptest::prelude::*;
    use rstest::*;

    use super::{BUILD_BATCH_SIZE, History, READ_PAGE};
    use crate::database::{Context, Sqlite};
    use crate::history::Version;
    use crate::history::store::{BuildChunk, HistoryRecord, HistoryStore};
    use crate::record::sqlite_store::SqliteStore;
    use crate::settings::test_local_timeout;

    /// The identical `History` literal used by both async tests.
    #[fixture]
    fn sample_history() -> History {
        History {
            id: "018cd4fe81757cd2aee65cd7861f9c81".parse().unwrap(),
            timestamp: "2024-01-04T00:00:00.000000+00:00".parse::<jiff::Timestamp>().unwrap(),
            duration: 100,
            exit: 0,
            command: "ls".to_owned(),
            cwd: "/".to_owned(),
            session: "018cd4fead897597852527a31c998059".to_owned(),
            cmd_origin: "test:test".parse::<CmdOrigin>().unwrap(),
            author: "test".to_owned(),
            intent: None,
            deleted_at: None,
            shell: None,
            author_kind: None,
        }
    }

    /// A `:memory:` `SqliteStore`, its `HostId`, and the `HistoryStore` built on it.
    ///
    /// Separate `:memory:` `SqliteStore` instances are INDEPENDENT databases, so the store
    /// and the `HistoryStore` layered on it must originate from a single fixture.
    #[fixture]
    async fn stores() -> (SqliteStore, HostId, HistoryStore) {
        let store = SqliteStore::in_memory(test_local_timeout()).await.unwrap();
        let host_id = HostId(atuin_common::utils::uuid_v7());
        let history_store = HistoryStore::new(store.clone(), host_id, [0u8; 32].into());
        (store, host_id, history_store)
    }

    fn assert_record_roundtrip(record: &HistoryRecord, expected_bytes: &[u8]) {
        let serialized = record.serialize().expect("failed to serialize history");
        assert_eq!(serialized.0, expected_bytes);

        let deserialized = HistoryRecord::deserialize(&serialized, Version::LATEST.name())
            .expect("failed to deserialize HistoryRecord");
        assert_eq!(&deserialized, record);

        // check the snapshot too
        let deserialized = HistoryRecord::deserialize(
            &DecryptedData(Vec::from(expected_bytes)),
            Version::LATEST.name(),
        )
        .expect("failed to deserialize HistoryRecord");
        assert_eq!(&deserialized, record);
    }

    #[rstest]
    #[case::create(
        HistoryRecord::Create(History {
            id: "018cd4fe81757cd2aee65cd7861f9c81".parse().unwrap(),
            timestamp: "2024-01-04T00:00:00.000000+00:00".parse::<jiff::Timestamp>().unwrap(),
            duration: 100,
            exit: 0,
            command: "ls".to_owned(),
            cwd: "/Users/ellie/src/github.com/atuinsh/atuin".to_owned(),
            session: "018cd4fead897597852527a31c998059".to_owned(),
            cmd_origin: "boop:ellie".parse::<CmdOrigin>().unwrap(),
            author: "ellie".to_owned(),
            intent: None,
            deleted_at: None,
            shell: Some("bash".to_owned()),
            author_kind: None,
        }),
        vec![
            204, 0, 196, 154, 205, 0, 2, 157, 217, 32, 48, 49, 56, 99, 100, 52, 102, 101, 56, 49,
            55, 53, 55, 99, 100, 50, 97, 101, 101, 54, 53, 99, 100, 55, 56, 54, 49, 102, 57, 99,
            56, 49, 207, 23, 166, 251, 212, 181, 82, 0, 0, 100, 0, 162, 108, 115, 217, 41, 47, 85,
            115, 101, 114, 115, 47, 101, 108, 108, 105, 101, 47, 115, 114, 99, 47, 103, 105, 116,
            104, 117, 98, 46, 99, 111, 109, 47, 97, 116, 117, 105, 110, 115, 104, 47, 97, 116, 117,
            105, 110, 217, 32, 48, 49, 56, 99, 100, 52, 102, 101, 97, 100, 56, 57, 55, 53, 57, 55,
            56, 53, 50, 53, 50, 55, 97, 51, 49, 99, 57, 57, 56, 48, 53, 57, 170, 98, 111, 111, 112,
            58, 101, 108, 108, 105, 101, 192, 165, 101, 108, 108, 105, 101, 192, 164, 98, 97, 115,
            104, 192,
        ]
    )]
    #[case::delete(
        HistoryRecord::Delete("018cd4fe81757cd2aee65cd7861f9c81".parse().unwrap()),
        vec![
            204, 1, 217, 32, 48, 49, 56, 99, 100, 52, 102, 101, 56, 49, 55, 53, 55, 99, 100, 50,
            97, 101, 101, 54, 53, 99, 100, 55, 56, 54, 49, 102, 57, 99, 56, 49,
        ]
    )]
    fn test_serialize_deserialize(#[case] record: HistoryRecord, #[case] expected_bytes: Vec<u8>) {
        assert_record_roundtrip(&record, &expected_bytes);
    }

    #[rstest]
    #[tokio::test]
    async fn test_history_skips_corrupt_records(
        #[future(awt)]
        #[from(stores)]
        parts: (SqliteStore, HostId, HistoryStore),
        #[from(sample_history)] history: History,
    ) {
        let (store, host_id, history_store) = parts;
        history_store.push(history.clone()).await.unwrap();

        // a record in the history tag encrypted with a different key - the store is corrupt,
        // or "mixed". it should be skipped, rather than breaking loading entirely.
        let corrupt = Record::builder()
            .host(Host::new(host_id))
            .version(RecordVersion::from(Version::LATEST.name()))
            .tag(RecordTag::History)
            .idx(1)
            .data(DecryptedData(vec![1, 2, 3]))
            .build();

        store.push(&corrupt.encrypt(&[1u8; 32].into())).await.unwrap();

        let records = history_store.history().await.unwrap();

        assert_eq!(records.len(), 1);
        assert_eq!(records[0], HistoryRecord::Create(history));
    }

    #[rstest]
    #[tokio::test]
    async fn test_incremental_build_returns_created_histories(
        #[future(awt)]
        #[from(stores)]
        parts: (SqliteStore, HostId, HistoryStore),
        #[from(sample_history)] history: History,
    ) {
        let (_store, _host_id, history_store) = parts;
        // `push` returns the RECORD id (record-store id-space), distinct from
        // `history.id` (the HistoryId). This distinction is the whole bug.
        let (record_id, _) = history_store.push(history.clone()).await.unwrap();

        let db = memory_db().await;

        let created = apply(&history_store, &db, &[record_id]).await.unwrap().concat();

        assert_eq!(created.len(), 1);
        assert_eq!(created[0], history);
    }

    /// Apply records to `db` chunk by chunk, the way the sync worker does.
    ///
    /// Returns the entries that each chunk saved. A delete chunk saves no entries.
    async fn apply(
        history_store: &HistoryStore,
        db: &Sqlite,
        ids: &[atuin_domain::record::RecordId],
    ) -> eyre::Result<Vec<Vec<History>>> {
        let mut created = Vec::new();
        let mut chunks = std::pin::pin!(history_store.incremental_build(db, ids));
        while let Some(chunk) = chunks.next().await {
            match chunk {
                BuildChunk::Create(chunk) => {
                    chunk.commit().await?;
                    created.push(chunk.histories().to_vec());
                }
                BuildChunk::Delete(chunk) => {
                    chunk.commit().await?;
                    created.push(Vec::new());
                }
            }
        }
        Ok(created)
    }

    async fn memory_db() -> Sqlite {
        Sqlite::in_memory(test_local_timeout()).await.unwrap()
    }

    fn history_n(n: usize) -> History {
        History {
            id: format!("{n:032x}").parse().unwrap(),
            timestamp: "2024-01-04T00:00:00.000000+00:00".parse::<jiff::Timestamp>().unwrap()
                + SignedDuration::from_secs(i64::conv(n)),
            command: format!("command {n}"),
            ..sample_history()
        }
    }

    /// Filtering is `Global` in these tests, so `list` only needs a plausible context.
    fn context() -> Context {
        Context {
            session: "018cd4fead897597852527a31c998059".to_owned(),
            cwd: "/".to_owned(),
            cmd_origin: "test:test".parse::<CmdOrigin>().unwrap(),
            host_id: "test".to_owned(),
            vcs_root: None,
        }
    }

    /// Each yielded batch is one `save_bulk`, so batch sizes are the transaction shape.
    async fn batch_sizes(
        history_store: &HistoryStore,
        db: &Sqlite,
        ids: &[atuin_domain::record::RecordId],
    ) -> Vec<usize> {
        apply(history_store, db, ids).await.unwrap().iter().map(Vec::len).collect()
    }

    /// `incremental_build` yields creates and deletes in record order. It writes nothing until a
    /// chunk is committed.
    #[rstest]
    #[tokio::test]
    async fn incremental_build_commits_only_when_asked(
        #[future(awt)]
        #[from(stores)]
        parts: (SqliteStore, HostId, HistoryStore),
    ) {
        let (_store, _host_id, history_store) = parts;
        let db = memory_db().await;

        let first = history_n(1);
        let (create_first, _) = history_store.push(first.clone()).await.unwrap();
        let (delete_first, _) = history_store.delete(first.id).await.unwrap();
        let (create_second, _) = history_store.push(history_n(2)).await.unwrap();
        let ids = [create_first, delete_first, create_second];

        let chunks: Vec<_> = history_store.incremental_build(&db, &ids).collect().await;
        let [BuildChunk::Create(create), BuildChunk::Delete(delete), BuildChunk::Create(_)] =
            chunks.as_slice()
        else {
            panic!("chunks out of order");
        };
        assert_eq!(create.histories(), std::slice::from_ref(&first));
        assert_eq!(delete.ids, [first.id]);
        let stored = db.list([], &context(), None, false, true, None).await.unwrap();
        assert!(stored.is_empty(), "nothing is written before a commit");

        create.commit().await.unwrap();
        assert_eq!(db.list([], &context(), None, false, true, None).await.unwrap().len(), 1);
        assert_eq!(delete.commit().await.unwrap().len(), 1, "it deleted a live row");
        assert!(db.list([], &context(), None, false, true, None).await.unwrap().is_empty());
        assert!(delete.commit().await.unwrap().is_empty(), "the row is already gone");
    }

    #[rstest]
    #[tokio::test]
    async fn creates_are_split_into_bounded_batches(
        #[future(awt)]
        #[from(stores)]
        parts: (SqliteStore, HostId, HistoryStore),
    ) {
        let (store, _host_id, history_store) = parts;
        let db = memory_db().await;

        let total = BUILD_BATCH_SIZE.get() + 3;
        history_store
            .push_batch((0..total).map(|n| HistoryRecord::Create(history_n(n))))
            .await
            .unwrap();
        let ids: Vec<_> =
            store.all_tagged(&RecordTag::History).await.unwrap().iter().map(|r| r.id).collect();

        assert_eq!(batch_sizes(&history_store, &db, &ids).await, vec![BUILD_BATCH_SIZE.get(), 3]);
    }

    #[rstest]
    #[tokio::test]
    async fn missing_and_undecodable_ids_are_skipped(
        #[future(awt)]
        #[from(stores)]
        parts: (SqliteStore, HostId, HistoryStore),
        #[from(sample_history)] history: History,
    ) {
        let (store, host_id, history_store) = parts;
        let db = memory_db().await;

        let (good, _) = history_store.push(history.clone()).await.unwrap();

        // Encrypted with a different key: present, but undecodable.
        let corrupt = Record::builder()
            .host(Host::new(host_id))
            .version(RecordVersion::from(Version::LATEST.name()))
            .tag(RecordTag::History)
            .idx(1)
            .data(DecryptedData(vec![1, 2, 3]))
            .build();
        let corrupt_id = corrupt.id;
        store.push(&corrupt.encrypt(&[1u8; 32].into())).await.unwrap();

        let missing = atuin_domain::record::RecordId(atuin_common::utils::uuid_v7());

        let created =
            apply(&history_store, &db, &[missing, good, corrupt_id]).await.unwrap().concat();

        assert_eq!(created, vec![history]);
    }

    /// An id that a build skips.
    enum Skipped {
        Missing,
        /// Its record is encrypted with another key.
        Undecodable,
        NotHistory,
    }

    impl Skipped {
        /// Store the record that the id belongs to, if any, at `idx`.
        async fn push(self, store: &SqliteStore, host_id: HostId, idx: usize) -> RecordId {
            let (tag, key) = match self {
                Self::Missing => return RecordId(atuin_common::utils::uuid_v7()),
                Self::Undecodable => (RecordTag::History, [1u8; 32]),
                Self::NotHistory => (RecordTag::Kv, [0u8; 32]),
            };
            let record = Record::builder()
                .host(Host::new(host_id))
                .version(RecordVersion::from(Version::LATEST.name()))
                .tag(tag)
                .idx(u64::conv(idx))
                .data(HistoryRecord::Create(history_n(idx)).serialize().unwrap())
                .build();
            store.push(&record.encrypt(&key.into())).await.unwrap();
            record.id
        }
    }

    /// A build applies creates and deletes in the order of the ids, even if a page ends between
    /// them. A repeated id is applied again, and each undecodable record is logged.
    #[rstest]
    fn a_build_follows_the_order_of_the_ids() {
        const ENTRIES: usize = READ_PAGE * 3 / 4;
        const REPEATED: usize = 20;

        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (history_store, db, records, undecodable, ids) = runtime.block_on(async {
            let (store, host_id, history_store) = stores().await;
            let records: Vec<_> = (0..ENTRIES)
                .map(history_n)
                .flat_map(|h| [HistoryRecord::Create(h.clone()), HistoryRecord::Delete(h.id)])
                .collect();
            let mut ids = history_store.push_records(&records).await.unwrap();
            let records: HashMap<_, _> = ids.iter().copied().zip(records).collect();
            ids.extend_from_within(..REPEATED);

            let mut undecodable = Vec::new();
            for idx in ids.len()..ids.len() + 5 {
                undecodable.push(Skipped::Undecodable.push(&store, host_id, idx).await);
                ids.push(Skipped::NotHistory.push(&store, host_id, idx).await);
                ids.push(Skipped::Missing.push(&store, host_id, idx).await);
            }
            ids.extend(&undecodable);
            (history_store, memory_db().await, records, undecodable, ids)
        });
        assert!(ids.len() > READ_PAGE);

        proptest!(ProptestConfig::with_cases(16), |(ids in Just(ids).prop_shuffle())| {
            let logs = capture_logs();
            let built: Vec<_> = runtime.block_on(
                history_store
                    .incremental_build(&db, &ids)
                    .flat_map(|chunk| {
                        stream::iter(match chunk {
                            BuildChunk::Create(chunk) => {
                                chunk.histories.into_iter().map(HistoryRecord::Create).collect()
                            }
                            BuildChunk::Delete(chunk) => {
                                chunk.ids.into_iter().map(HistoryRecord::Delete).collect::<Vec<_>>()
                            }
                        })
                    })
                    .collect(),
            );
            let want: Vec<_> = ids.iter().filter_map(|id| records.get(id).cloned()).collect();
            prop_assert_eq!(built, want);

            let undecodable = ids.iter().filter(|id| undecodable.contains(id));
            let logs = logs.get().iter().map(|log| log.message.clone()).collect::<Vec<_>>();
            let logs = logs.iter().filter(|log| log.starts_with("failed to decode"));
            for (log, id) in logs.zip_eq(undecodable) {
                let want = format!("failed to decode history record {}, skipping: ", id.0);
                prop_assert!(log.starts_with(&want), "{}", log);
            }
        });
    }

    /// An unreadable row fails the query for its whole page. A build still applies the other
    /// records of the page.
    #[rstest]
    #[tokio::test]
    async fn an_unreadable_row_costs_only_its_own_record(
        #[future(awt)]
        #[from(stores)]
        parts: (SqliteStore, HostId, HistoryStore),
    ) {
        let (store, _host_id, history_store) = parts;
        let records: Vec<_> = (0..3).map(|n| HistoryRecord::Create(history_n(n))).collect();
        let ids = history_store.push_records(&records).await.unwrap();
        db::query("update store set cek = x'00' where id = ?1")
            .bind(ids[1].as_hyphenated().to_string())
            .execute(store.pool())
            .await
            .unwrap();
        assert!(store.get_many(&ids).await.is_err());

        let logs = capture_logs();
        let created = apply(&history_store, &memory_db().await, &ids).await.unwrap().concat();

        assert_eq!(created, [history_n(0), history_n(2)]);
        assert!(
            logs.get()
                .iter()
                .any(|log| log.message.starts_with("failed to read 3 history records"))
        );
    }

    #[rstest]
    #[tokio::test]
    async fn a_database_error_aborts_the_build(
        #[future(awt)]
        #[from(stores)]
        parts: (SqliteStore, HostId, HistoryStore),
        #[from(sample_history)] history: History,
    ) {
        let (_store, _host_id, history_store) = parts;
        let (record_id, _) = history_store.push(history).await.unwrap();

        let db = memory_db().await;
        db.close().await;

        assert!(history_store.build_all(&db, &[record_id]).await.is_err());
    }

    /// A full rebuild never writes a row for an id the store also deletes. The end state (deleted
    /// absent, kept present) is what this pins; that no row is written even transiently is by
    /// construction of `build`, which filters the creates before touching the database.
    #[rstest]
    #[tokio::test]
    async fn build_skips_rows_the_store_deletes(
        #[future(awt)]
        #[from(stores)]
        parts: (SqliteStore, HostId, HistoryStore),
        #[from(sample_history)] history: History,
    ) {
        let (_store, _host_id, history_store) = parts;
        let deleted_id = history.id;
        let mut kept = history.clone();
        kept.id = "018cd4fe81757cd2aee65cd7861f9c82".parse().unwrap();
        history_store.push(history).await.unwrap();
        history_store.delete(deleted_id).await.unwrap();
        history_store.push(kept.clone()).await.unwrap();

        let db = memory_db().await;
        history_store.build(&db).await.unwrap();

        assert!(db.load(deleted_id).await.unwrap().is_none());
        assert!(db.load(kept.id).await.unwrap().is_some());
    }

    /// A batch delete appends one tombstone per id, in order, on consecutive indices, and
    /// applying them empties the db of exactly those rows.
    #[rstest]
    #[tokio::test]
    async fn delete_batch_appends_ordered_tombstones(
        #[future(awt)]
        #[from(stores)]
        parts: (SqliteStore, HostId, HistoryStore),
    ) {
        let (store, host_id, history_store) = parts;
        let db = memory_db().await;

        let histories: Vec<_> = (0..3).map(history_n).collect();
        let mut created = Vec::new();
        for h in &histories {
            created.push(history_store.push(h.clone()).await.unwrap().0);
        }
        history_store.build_all(&db, &created).await.unwrap();

        let doomed = [histories[0].id, histories[2].id];
        let tombstones = history_store.delete_batch(doomed).await.unwrap();
        assert_eq!(tombstones.len(), 2);

        let series = RecordSeriesKey::new(host_id, RecordTag::History);
        assert_eq!(store.last(&series).await.unwrap().unwrap().idx, 4);
        for (n, (record_id, id)) in tombstones.iter().zip(doomed).enumerate() {
            let record = store.get(*record_id).await.unwrap();
            assert_eq!(record.idx, 3 + u64::conv(n));
            let decoded = HistoryRecord::deserialize(
                &record.decrypt(&[0u8; 32].into()).unwrap().data,
                record.version.as_str(),
            )
            .unwrap();
            assert_eq!(decoded, HistoryRecord::Delete(id));
        }

        history_store.build_all(&db, &tombstones).await.unwrap();
        assert!(db.load(histories[0].id).await.unwrap().is_none());
        assert!(db.load(histories[1].id).await.unwrap().is_some());
        assert!(db.load(histories[2].id).await.unwrap().is_none());
        assert!(history_store.delete_batch([]).await.unwrap().is_empty());
    }
}
