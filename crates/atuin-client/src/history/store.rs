use std::collections::HashSet;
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
use futures::{Stream, StreamExt, future, stream};
use indicatif::{ProgressBar, ProgressState, ProgressStyle};
use itertools::Itertools as _;
use tracing::instrument;
use tracing_futures::Instrument;

use super::{History, HistoryId, Version};
use crate::database::{DeletedLiveRows, Sqlite, query_context};
use crate::record::sqlite_store::SqliteStore;
use crate::settings::Settings;

const HOST_ID_CLOCK_SKEW_NANOS: i128 = 5 * 60 * 1_000_000_000;
const HOST_ID_MAX_DELAY_NANOS: i128 = 24 * 60 * 60 * 1_000_000_000;

/// Infers a command's host ID from a record created close to the command's end.
///
/// A small negative delay allows for clock changes. The record's host is the install that
/// wrote it, so a recent import can still be attributed to the wrong install.
fn trusted_host_id(host: HostId, record_created: u64, history: &History) -> Option<HostId> {
    let ended = history.timestamp.as_nanosecond() + i128::from(history.duration.max(0));
    let delay = i128::from(record_created) - ended;
    (-HOST_ID_CLOCK_SKEW_NANOS..HOST_ID_MAX_DELAY_NANOS).contains(&delay).then_some(host)
}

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
    /// Sets a created entry's host ID from the host and creation time of the record that holds it.
    /// Delete records are returned unchanged.
    fn with_record_host(self, host: HostId, record_created: u64) -> Self {
        match self {
            Self::Create(mut history) => {
                history.host_id = trusted_host_id(host, record_created, &history);
                Self::Create(history)
            }
            Self::Delete(id) => Self::Delete(id),
        }
    }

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
}

/// How many entries `incremental_build` holds in memory, and the most it puts into a single
/// `save_bulk`/`delete_rows` transaction.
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

/// How many records `incremental_build` decodes concurrently. Decoding is read-then-decrypt per
/// record; overlapping the reads keeps the record store's pool busy without unbounded fan-out.
/// Kept under the store's connection pool size so decodes don't starve other readers.
const DECODE_CONCURRENCY: usize = 4;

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

    /// Fill missing host IDs on existing live rows and remove existing rows from this chunk.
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
            let ids: Vec<_> = self
                .histories
                .iter()
                .filter(|h| existing.contains(&h.id))
                .filter_map(|h| Some((h.id, h.host_id?)))
                .collect();
            self.database.set_host_ids(&ids).await?;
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
            let id = record.id;
            match self.decode_record(&record) {
                Ok(hist) => ret.push(hist),
                Err(e) => {
                    warn!("failed to decode history record {}, skipping: {e}", id.0);
                    skipped += 1;
                }
            }
        }

        if skipped > 0 {
            userio::log::warn!("history-records-skipped", skipped = skipped);
        }

        Ok(ret)
    }

    /// Fill missing host IDs from records already in the local store.
    ///
    /// Concurrent scans can write the same batches safely. Unreadable records are reported
    /// and skipped as in history rebuild. A storage error leaves the scan incomplete.
    pub async fn backfill_host_ids(&self, database: &Sqlite) -> Result<()> {
        if database.host_id_backfill_complete().await? {
            return Ok(());
        }
        let mut skipped = 0;
        let status = self.store.status().await?;
        for (host, tags) in status.hosts.into_iter().sorted_by_key(|(host, _)| *host) {
            let Some(&tail) = tags.get(&RecordTag::History) else {
                continue;
            };
            let series = RecordSeriesKey::new(host, RecordTag::History);
            let mut next = 0;
            while next <= tail {
                let records =
                    self.store.next(&series, next, u64::conv(BUILD_BATCH_SIZE.get())).await?;
                if records.is_empty() {
                    break;
                }
                next = records.last().expect("nonempty page").idx + 1;
                let mut ids = Vec::with_capacity(records.len());
                for record in records.into_iter().take_while(|record| record.idx <= tail) {
                    let id = record.id;
                    match self.decode_record(&record) {
                        Ok(HistoryRecord::Create(history)) => {
                            if let Some(host) = history.host_id {
                                ids.push((history.id, host));
                            }
                        }
                        Ok(HistoryRecord::Delete(_)) => {}
                        Err(err) => {
                            warn!(?id, %err, "failed to decode history record during host ID backfill");
                            skipped += 1;
                        }
                    }
                }
                database.set_host_ids(&ids).await?;
            }
        }
        if skipped > 0 {
            userio::log::warn!("history-records-skipped", skipped = skipped);
        }
        database.finish_host_id_backfill().await?;
        Ok(())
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
        for batch in creates.chunks(BUILD_BATCH_SIZE.get()) {
            let ids: Vec<_> = batch.iter().filter_map(|h| Some((h.id, h.host_id?))).collect();
            database.set_host_ids(&ids).await?;
        }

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
        // Group the concurrent per-record decodes under one span so the whole
        // decode fan-out shows as a single unit (each `decode` nests under it).
        let records = stream::iter(ids)
            .map(move |id| async move { self.decode(*id).await })
            .buffered(DECODE_CONCURRENCY)
            .filter_map(future::ready)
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

    /// Read a record and decode it, or `None` if it is missing, not history, or undecodable.
    #[instrument(level = "trace", skip_all, fields(host = ?self.host_id, id = ?id))]
    async fn decode(&self, id: RecordId) -> Option<HistoryRecord> {
        let record = self.store.get(id).await.ok()?;

        if record.tag != RecordTag::History {
            return None;
        }

        match self.decode_record(&record) {
            Ok(record) => Some(record),
            Err(e) => {
                warn!("failed to decode history record {}, skipping: {e}", id.0);
                None
            }
        }
    }

    fn decode_record(&self, record: &Record<paseto_v4::EncryptedData>) -> Result<HistoryRecord> {
        let (host, created) = (record.host.id, record.timestamp);
        let version = record.version.clone();
        if Version::from_name(version.as_str()).is_none() {
            bail!("unknown history version {version:?}");
        }
        let decrypted = record.decrypt(&self.encryption_key)?;
        HistoryRecord::deserialize(&decrypted.data, version.as_str())
            .map(|history| history.with_record_host(host, created))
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
                BuildChunk::Create(mut chunk) => {
                    chunk.skip_existing().await?;
                    chunk.commit().await?;
                }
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
    use atuin_domain::record::{
        CmdOrigin, DecryptedData, Host, HostId, Record, RecordSeriesKey, RecordTag, RecordVersion,
    };
    use easy_cast::Conv;
    use futures::StreamExt;
    use jiff::SignedDuration;
    use rstest::*;

    use super::{BUILD_BATCH_SIZE, History};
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
            cmd_origin: CmdOrigin::try_from("test:test").unwrap(),
            author: "test".to_owned(),
            intent: None,
            deleted_at: None,
            shell: None,
            author_kind: None,
            host_id: None,
        }
    }

    const SECOND: i64 = 1_000_000_000;
    const DAY: i64 = 24 * 60 * 60 * SECOND;

    #[rstest]
    #[case::live_push(SECOND, SECOND, true)]
    #[case::clock_behind(SECOND, -SECOND, true)]
    #[case::at_skew_limit(SECOND, -300 * SECOND, true)]
    #[case::outside_skew_limit(SECOND, -300 * SECOND - 1, false)]
    #[case::long_command(3 * DAY, 30 * SECOND, true)]
    #[case::unfinished(-1, SECOND, true)]
    #[case::recent_import(0, DAY / 2, true)]
    #[case::just_inside(0, DAY - 1, true)]
    #[case::at_window(0, DAY, false)]
    #[case::migrated_later(SECOND, 90 * DAY, false)]
    fn record_host_is_trusted_soon_after_the_command(
        mut sample_history: History,
        #[case] duration: i64,
        #[case] created_after_end: i64,
        #[case] trusted: bool,
    ) {
        sample_history.duration = duration;
        let ended = sample_history.timestamp.as_nanosecond() + i128::from(duration.max(0));
        let created = u64::try_from(ended + i128::from(created_after_end)).unwrap();
        let host = HostId(atuin_common::utils::uuid_v7());

        let expected = trusted.then_some(host);
        assert_eq!(super::trusted_host_id(host, created, &sample_history), expected);
        let HistoryRecord::Create(built) =
            HistoryRecord::Create(sample_history).with_record_host(host, created)
        else {
            unreachable!("a create record stays a create record");
        };
        assert_eq!(built.host_id, expected);
    }

    #[rstest]
    fn delete_records_ignore_the_record_host(sample_history: History) {
        let delete = HistoryRecord::Delete(sample_history.id);
        let host = HostId(atuin_common::utils::uuid_v7());
        assert_eq!(delete.clone().with_record_host(host, 0), delete);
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
            cmd_origin: CmdOrigin::try_from("boop:ellie").unwrap(),
            author: "ellie".to_owned(),
            intent: None,
            deleted_at: None,
            shell: Some("bash".to_owned()),
            author_kind: None,
            host_id: None,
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
            cmd_origin: CmdOrigin::try_from("test:test").unwrap(),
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

    #[rstest]
    #[tokio::test]
    async fn a_run_of_creates_is_one_bulk_write(
        #[future(awt)]
        #[from(stores)]
        parts: (SqliteStore, HostId, HistoryStore),
    ) {
        let (_store, _host_id, history_store) = parts;
        let db = memory_db().await;

        let mut ids = Vec::new();
        for n in 0..25 {
            let (id, _) = history_store.push(history_n(n)).await.unwrap();
            ids.push(id);
        }

        assert_eq!(batch_sizes(&history_store, &db, &ids).await, vec![25]);
        assert_eq!(db.list([], &context(), None, false, true, None).await.unwrap().len(), 25);
    }

    /// The create before a delete is flushed on its own rather than grouped with the create
    /// after it - which is what keeps the order intact.
    #[rstest]
    #[tokio::test]
    async fn interleaved_creates_and_deletes_keep_their_order(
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

        // Three flushes: the create, the delete (which creates nothing), then the create.
        let ids = [create_first, delete_first, create_second];
        assert_eq!(batch_sizes(&history_store, &db, &ids).await, vec![1, 0, 1]);

        // Had the delete been applied before the create, `first` would still be present.
        let stored = db.list([], &context(), None, false, true, None).await.unwrap();
        assert_eq!(stored.iter().map(|h| h.command.as_str()).collect::<Vec<_>>(), vec![
            "command 2"
        ]);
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

    #[rstest]
    #[tokio::test]
    async fn backfill_is_safe_to_repeat_and_scoped_to_the_history_database(
        #[future(awt)] stores: (SqliteStore, HostId, HistoryStore),
    ) {
        let (_, host, store) = stores;
        let mut recent = history_n(1);
        recent.timestamp = jiff::Timestamp::now();
        let old = history_n(2);
        store.push(recent.clone()).await.unwrap();
        store.push(old.clone()).await.unwrap();

        for db in [memory_db().await, memory_db().await] {
            db.save(&recent).await.unwrap();
            db.save(&old).await.unwrap();
            let (first, second) =
                tokio::join!(store.backfill_host_ids(&db), store.backfill_host_ids(&db));
            first.unwrap();
            second.unwrap();
            assert!(db.host_id_backfill_complete().await.unwrap());
            assert_eq!(db.host_id_generation().await.unwrap(), 1);
            assert_eq!(db.load(recent.id).await.unwrap().unwrap().host_id, Some(host));
            assert_eq!(db.load(old.id).await.unwrap().unwrap().host_id, None);
        }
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
        let (_store, host_id, history_store) = parts;
        let deleted_id = history.id;
        let mut kept = history.clone();
        kept.timestamp = jiff::Timestamp::now();
        kept.id = "018cd4fe81757cd2aee65cd7861f9c82".parse().unwrap();
        history_store.push(history).await.unwrap();
        history_store.delete(deleted_id).await.unwrap();
        history_store.push(kept.clone()).await.unwrap();

        let db = memory_db().await;
        db.save(&kept).await.unwrap();
        history_store.build(&db).await.unwrap();

        assert!(db.load(deleted_id).await.unwrap().is_none());
        assert_eq!(db.load(kept.id).await.unwrap().unwrap().host_id, Some(host_id));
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
