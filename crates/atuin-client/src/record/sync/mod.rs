//! The core sync session that Atuin uses.
//!
//! The role of sync is to sync records between a remote server and a local client. There are two
//! core terms important to note:
//!
//! - Packfiles -- A packfile is a "bundle" of [`Record`]s.
//! - Loose pages -- Servers offer pagination of [`Record`]s and [`Record`]s. In effect, the server
//!   has an RPC call to query for N records. This query returns a page of "loose" records, where
//!   loose refers to the fact that these records are not packed into packfiles.
//!
//! TODO(markovejnovic): Migrate this outside of `record/`, since it handles a lot more than just
//!                      records.
//!
//! > do a sync :O
use std::cmp::Ordering;
use std::fmt::Write;
use std::num::NonZeroU64;

use atuin_common::encryption::paseto_v4;
use atuin_common::range::{Chunks, RangeExt};
use atuin_common::userio;
use atuin_domain::caps::{PackfileCap, PageSizeCap};
use atuin_domain::record::{
    Diff, EncryptedData, Record, RecordId, RecordIdx, RecordSeriesKey, RecordStatus, RecordTag,
};
use easy_cast::Conv;
use eyre::Result;
use futures::{StreamExt, TryStreamExt, stream};
use indicatif::{ProgressBar, ProgressState, ProgressStyle};
use thiserror::Error;
use tokio::sync::Mutex;
use tracing::instrument;

use super::sqlite_store::SqliteStore;
use crate::api_client::Client;
use crate::packfile::PackedPackfile;
use crate::packfile::record::{PackManifestRecordView, ParsingError, UnpackError};
use crate::settings::SyncMode;

mod builder;
pub use builder::{ClientSource, SyncSessionBuilder, SyncSessionInit};

/// How many packfile blobs to download concurrently within a single page. (Uploads are batched by
/// [`Client::upload_packfiles`](crate::api_client::Client::upload_packfiles).)
const MAX_CONCURRENT_PACKFILE_TRANSFERS: usize = 16;

/// How many packfile manifests to pack concurrently before handing a page's blobs to the client.
const MAX_CONCURRENT_PACKS: usize = 16;

/// Records requested per sync page unless overridden with [`SyncSession::with_page_size`].
pub const DEFAULT_PAGE_SIZE: NonZeroU64 = NonZeroU64::new(100).unwrap();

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
}

#[derive(Debug, Error)]
pub(crate) enum PackfileDownloadError {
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
    /// Whether repeating the same download operation would definitively fail.
    fn is_permanent(&self) -> bool {
        match self {
            Self::PackManifest(_) => true,
            Self::Unpack(_) => true,
            Self::Api(_) | Self::Store(_) => false,
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Operation {
    // Either upload or download until the states matches the below
    Upload {
        local: RecordIdx,
        remote: Option<RecordIdx>,
        series: RecordSeriesKey,
    },
    Download {
        remote: RecordIdx,
        series: RecordSeriesKey,
    },
    Noop {
        series: RecordSeriesKey,
    },
}

/// Drives atuin's sync.
#[derive(Clone)]
pub struct SyncSession {
    client: Client,
    store: SqliteStore,
    /// An explicit page-size override set via [`Self::with_page_size`]. When `None`, the page size
    /// is negotiated from the server's capabilities. See [`Self::get_page_size`].
    page_size_override: Option<NonZeroU64>,
    /// Whether sync uploads and downloads, uploads only, or refuses to run.
    mode: SyncMode,
}

/// A [`SyncSession`] paired with an encryption key, for the operations that encrypt or decrypt.
/// Obtained from [`SyncSession::keyed`].
pub struct Keyed<'k> {
    session: &'k SyncSession,
    key: &'k paseto_v4::Key,
    /// Cached result of verifying `key` against the remote.
    key_check: Mutex<Option<Option<SyncError>>>,
}

impl SyncSession {
    /// Set how many records each sync page requests, overriding capability negotiation.
    #[must_use]
    pub fn with_page_size(mut self, page_size: NonZeroU64) -> Self {
        self.page_size_override = Some(page_size);
        self
    }

    /// Set the sync mode, overriding the mode read from settings.
    #[must_use]
    pub const fn with_mode(mut self, mode: SyncMode) -> Self {
        self.mode = mode;
        self
    }

    /// How many records each sync page requests.
    async fn get_page_size(&self) -> NonZeroU64 {
        match self.page_size_override {
            Some(page_size) => page_size,
            None => self
                .client
                .caps()
                .get_server::<PageSizeCap>()
                .await
                .ok()
                .flatten()
                .and_then(|cap| NonZeroU64::new(cap.page_size))
                .unwrap_or(DEFAULT_PAGE_SIZE),
        }
    }

    /// Pair this session with an encryption `key` to run the crypto-touching sync operations.
    #[must_use]
    pub const fn keyed<'k>(&'k self, key: &'k paseto_v4::Key) -> Keyed<'k> {
        Keyed {
            session: self,
            key,
            key_check: Mutex::const_new(None),
        }
    }

    /// Verify that `key` can decrypt the remote's data. [`Option::None`] when the key is good.
    async fn check_encryption_key(&self, key: &paseto_v4::Key) -> Option<SyncError> {
        let remote_index = match self.record_status().await {
            Ok(idx) => idx,
            Err(e) => return Some(e),
        };

        self.check_key_against_index(key, &remote_index).await
    }

    /// As [`Self::check_encryption_key`], but against an already-fetched `remote_index`.
    async fn check_key_against_index(
        &self,
        key: &paseto_v4::Key,
        remote_index: &RecordStatus,
    ) -> Option<SyncError> {
        let sample = remote_index
            .hosts
            .iter()
            .flat_map(|(host, tags)| {
                tags.keys().map(move |tag| RecordSeriesKey::new(*host, tag.clone()))
            })
            // Plaintext series (packfile manifests) would fail decryption with any key, so they
            // can't be used to check whether the local key matches the remote.
            .find(|series| !series.tag.is_plaintext());

        let series = sample?;

        let record = match self.client.records(&series).first_from(0).await {
            Ok(Some(record)) => record,
            Ok(None) => return None,
            Err(e) => {
                return Some(SyncError::RemoteRequestError {
                    msg: format!("{e:#}"),
                });
            }
        };

        record.decrypt(key).err().map(|_| SyncError::WrongKey)
    }

    /// Fetch the remote's record status index.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn record_status(&self) -> Result<RecordStatus, SyncError> {
        self.client.record_status().await.map_err(|e| SyncError::RemoteRequestError {
            msg: format!("{e:#}"),
        })
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn diff(&self) -> Result<(Vec<Diff>, RecordStatus), SyncError> {
        let local_index = self.store.status().await.map_err(|e| SyncError::LocalStoreError {
            msg: format!("{e:#}"),
        })?;

        let remote_index =
            self.client.record_status().await.map_err(|e| SyncError::RemoteRequestError {
                msg: format!("{e:#}"),
            })?;

        let diff = local_index.diff(&remote_index);

        Ok((diff, remote_index))
    }

    // Take a diff and resolve it into a set of operations. In theory this could be done as a part of
    // the diffing stage, but it's easier to reason about and test this way. It needs none of the
    // session's state, so it's an associated function rather than a method.
    #[instrument(level = "trace", skip_all, fields(n_diffs = diffs.len()), err)]
    pub fn operations(diffs: Vec<Diff>) -> Result<Vec<Operation>, SyncError> {
        let mut operations = diffs
            .into_iter()
            .map(|diff| match (diff.local, diff.remote) {
                // We both have it! Could be either. Compare.
                (Some(local), Some(remote)) => Ok(match local.cmp(&remote) {
                    Ordering::Equal => Operation::Noop {
                        series: diff.series,
                    },
                    Ordering::Greater => Operation::Upload {
                        local,
                        remote: Some(remote),
                        series: diff.series,
                    },
                    Ordering::Less => Operation::Download {
                        remote,
                        series: diff.series,
                    },
                }),

                // Remote has it, we don't. Gotta be download
                (None, Some(remote)) => Ok(Operation::Download {
                    remote,
                    series: diff.series,
                }),

                // We have it, remote doesn't. Gotta be upload.
                (Some(local), None) => Ok(Operation::Upload {
                    local,
                    remote: None,
                    series: diff.series,
                }),

                // something is pretty fucked.
                (None, None) => Err(SyncError::SyncLogicError {
                    msg: String::from(
                        "diff has nothing for local or remote - (host, tag) does not exist",
                    ),
                }),
            })
            .collect::<Result<Vec<_>, _>>()?;

        // sort them - purely so we have a stable testing order, and can rely on
        // same input = same output
        // We can sort by ID so long as we continue to use UUIDv7 or something
        // with the same properties
        operations.sort_by_key(|op| match op {
            Operation::Noop { series } => (0u8, series.host_id, 0u8, series.tag.clone()),
            Operation::Upload { series, .. } => (1u8, series.host_id, 0u8, series.tag.clone()),
            Operation::Download { series, .. } => {
                // Packfile manifests must expand before the history download runs, as that
                // `sync_download` will dedupe will have a chance at avoiding unnecessary downloads.
                let tag_priority = if series.tag == RecordTag::Packfile {
                    0u8
                } else {
                    1u8
                };
                (2u8, series.host_id, tag_priority, series.tag.clone())
            }
        });

        Ok(operations)
    }
}

impl Keyed<'_> {
    // TODO(markovejnovic): Seriously revisit the syncing logic and coupling.
    #[instrument(
        level = "trace",
        skip_all,
        fields(host = ?series.host_id, tag = ?series.tag, local, remote = ?remote),
        err
    )]
    async fn sync_upload(
        &self,
        series: &RecordSeriesKey,
        local: RecordIdx,
        remote: Option<RecordIdx>,
    ) -> Result<u64, SyncError> {
        let page_size = self.session.get_page_size().await.get();
        let store = &self.session.store;
        let client = &self.session.client;
        // The first record the remote *doesn't* have.
        let first_missing_remote = remote.map_or(0, |n| n + 1);
        let expected = local + 1 - first_missing_remote;
        let mut next_idx = first_missing_remote;
        let mut uploaded = 0;

        let pb = ProgressBar::new(expected);
        pb.set_style(
            ProgressStyle::with_template(
                "{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] \
                 {human_pos}/{human_len} ({eta})",
            )
            .unwrap()
            .with_key("eta", |state: &ProgressState, w: &mut dyn Write| {
                write!(w, "{:.1}s", state.eta().as_secs_f64()).unwrap();
            })
            .progress_chars("#>-"),
        );

        userio::log::info!(
            "sync-upload-start",
            count = expected,
            host = series.host_id.0.as_simple().to_string(),
            tag = series.tag.to_string()
        );

        while next_idx <= local {
            let page = store.next(series, next_idx, page_size).await.map_err(|e| {
                error!("failed to read upload page: {e:?}");

                SyncError::LocalStoreError {
                    msg: format!("{e:#}"),
                }
            })?;

            let Some(last) = page.last() else {
                break;
            };
            next_idx = last.idx + 1;

            if series.tag == RecordTag::Packfile {
                let key = self.key.clone();
                let store = store.clone();
                let packed: Vec<_> = stream::iter(page.iter().cloned())
                    .map(|manifest| {
                        let (store, key) = (store.clone(), key.clone());
                        async move {
                            let view = PackManifestRecordView::new(&manifest)?;
                            let (blob, ids) = view.pack_records(&store, key).await?;
                            Ok::<_, eyre::Report>(PackedPackfile {
                                manifest_id: view.record.id,
                                records: ids,
                                blob,
                            })
                        }
                    })
                    .buffered(MAX_CONCURRENT_PACKS)
                    .try_collect()
                    .await
                    .map_err(|e| {
                        error!("failed to pack packfile: {e}");
                        SyncError::RemoteRequestError {
                            msg: format!("{e:#}"),
                        }
                    })?;
                client
                    .upload_packfiles(stream::iter(packed.into_iter().map(Ok::<_, eyre::Report>)))
                    .await
                    .map_err(|e| {
                        error!("failed to upload packfile: {e}");
                        SyncError::RemoteRequestError {
                            msg: format!("{e:#}"),
                        }
                    })?;
            }

            client.post_records(&page).await.map_err(|e| {
                error!("failed to post records: {e:?}");

                SyncError::RemoteRequestError {
                    msg: format!("{e:#}"),
                }
            })?;

            uploaded += u64::conv(page.len());
            pb.set_position(next_idx - first_missing_remote);
        }

        pb.finish_with_message("Uploaded records");

        Ok(uploaded)
    }

    // TODO(markovejnovic): Seriously revisit the syncing logic and coupling.
    #[instrument(
        level = "trace",
        skip_all,
        fields(host = ?series.host_id, tag = ?series.tag, remote = ?remote),
        err
    )]
    async fn sync_download(
        &self,
        series: &RecordSeriesKey,
        remote: RecordIdx,
    ) -> Result<Vec<RecordId>, SyncError> {
        let page_size = self.session.get_page_size().await.get();
        let store = &self.session.store;
        // Scan the database to find the first missing local index, rather than assuming it's one
        // more than the highest local index. A prior packfile op for this host may have expanded a
        // pack whose history landed ABOVE a still-missing index; keying off the highest index would
        // never fetch the hole before it. Start from the actual missing index; records already
        // present above it will be "unnecessarily" redownloaded, but this is a no-op.
        let first_missing_local =
            store.first_gap(series, 0).await.map_err(|e| SyncError::LocalStoreError {
                msg: format!("{e:#}"),
            })?;

        // The latest record index we have locally. A hole below it should be rare, so we warn,
        // then step over any holes the server can't fill instead of re-downloading everything
        // above them on every sync.
        let latest = store
            .last(series)
            .await
            .map_err(|e| SyncError::LocalStoreError {
                msg: format!("{e:#}"),
            })?
            .map(|record| record.idx);

        let start = match latest {
            Some(head) if first_missing_local < head => {
                tracing::warn!(
                    "first missing record index is {first_missing_local}, but latest record is \
                     {head}"
                );
                // `None`: the server holds nothing from the hole up, so there is nothing to fetch.
                self.first_fetchable(series, first_missing_local).await?.unwrap_or(remote + 1)
            }
            _ => first_missing_local,
        };

        let expected = (remote + 1).saturating_sub(start);

        userio::log::info!(
            "sync-download-start",
            count = expected,
            host = series.host_id.0.as_simple().to_string(),
            tag = series.tag.to_string()
        );

        let pb = ProgressBar::new(expected);
        pb.set_style(
            ProgressStyle::with_template(
                "{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] \
                 {human_pos}/{human_len} ({eta})",
            )
            .unwrap()
            .with_key("eta", |state: &ProgressState, w: &mut dyn Write| {
                write!(w, "{:.1}s", state.eta().as_secs_f64()).unwrap();
            })
            .progress_chars("#>-"),
        );

        let chunks = (start..start + expected).chunks(page_size);
        let ret = self.download_pages(series, chunks, &pb).await?;

        pb.finish_with_message("Downloaded records");

        Ok(ret)
    }

    /// The first index at or after `gap` that we lack and the server has, if any. `gap` must be an
    /// index we lack.
    async fn first_fetchable(
        &self,
        series: &RecordSeriesKey,
        mut gap: RecordIdx,
    ) -> Result<Option<RecordIdx>, SyncError> {
        loop {
            let first = self.session.client.records(series).first_from(gap).await.map_err(|e| {
                SyncError::RemoteRequestError {
                    msg: format!("{e:#}"),
                }
            })?;
            let Some(record) = first else {
                return Ok(None);
            };
            // `<` only if the server ignores `start`; settle on `gap` rather than loop on it.
            if record.idx <= gap {
                return Ok(Some(gap));
            }

            gap = self.session.store.first_gap(series, record.idx).await.map_err(|e| {
                SyncError::LocalStoreError {
                    msg: format!("{e:#}"),
                }
            })?;
            // The server just returned `record.idx`, so if we lack it, it's fetchable.
            if gap == record.idx {
                return Ok(Some(gap));
            }
        }
    }

    #[instrument(level = "trace", skip_all, fields(id = ?manifest.id), err)]
    async fn download_packed(
        &self,
        manifest: &Record<EncryptedData>,
    ) -> Result<Vec<RecordId>, PackfileDownloadError> {
        let view = PackManifestRecordView::new(manifest)?;
        let store = &self.session.store;

        // Skip only if this manifest's whole covered range is already present locally.
        let range = view.range();
        let present = store
            .count_in(&RecordSeriesKey::new(view.record.host.id, RecordTag::History), &range)
            .await
            .map_err(PackfileDownloadError::Store)?;
        if present == range.end - range.start {
            // Range already available locally. Return the IDs.
            let existing = view
                .load_encrypted_packed_records(store)
                .await
                .map_err(|e| PackfileDownloadError::Store(e.into()))?;
            return Ok(existing.iter().map(|r| r.id).collect());
        }

        let blob = self
            .session
            .client
            .download_packfile(view.record.id)
            .await
            .map_err(PackfileDownloadError::Api)?;

        let records = view.unpack_records(blob, self.key.clone()).await?;
        let ids: Vec<RecordId> = records.iter().map(|record| record.id).collect();

        store.push_batch(records.iter()).await.map_err(PackfileDownloadError::Store)?;

        Ok(ids)
    }

    /// Download the record pages the `chunks` cover into the local store, gracefully handling any
    /// packfiles along the way.
    #[instrument(level = "trace", skip_all, err)]
    async fn download_pages(
        &self,
        series: &RecordSeriesKey,
        chunks: Chunks<RecordIdx>,
        pb: &ProgressBar,
    ) -> Result<Vec<RecordId>, SyncError> {
        let mut ret = Vec::new();
        let mut progress = 0u64;

        let pages = self.session.client.records(series).stream(chunks);
        futures::pin_mut!(pages);
        while let Some(page) = pages.next().await {
            let page = page.map_err(|e| SyncError::RemoteRequestError {
                msg: format!("{e:#}"),
            })?;

            // A packfile manifest's history must land in the store *before* the manifest itself, so
            // a stored manifest always has its records. Loose pages have no such step.
            if series.tag == RecordTag::Packfile {
                ret.extend(self.expand_manifests(&page).await?);
            }

            self.session.store.push_batch(page.iter()).await.map_err(|e| {
                SyncError::LocalStoreError {
                    msg: format!("{e:#}"),
                }
            })?;

            ret.extend(page.iter().map(|f| f.id));

            progress += u64::conv(page.len());
            pb.set_position(progress);
        }

        Ok(ret)
    }

    /// Expand every packfile manifest in `page`, committing the history it covers into the local
    /// store. A manifest that can never expand is logged and skipped.
    #[instrument(level = "trace", skip_all, fields(count = page.len()), err)]
    async fn expand_manifests(
        &self,
        page: &[Record<EncryptedData>],
    ) -> Result<Vec<RecordId>, SyncError> {
        let mut ids = Vec::new();

        let mut downloads = stream::iter(0..page.len())
            .map(|i| self.download_packed(&page[i]))
            .buffered(MAX_CONCURRENT_PACKFILE_TRANSFERS)
            .enumerate();

        while let Some((i, result)) = downloads.next().await {
            match result {
                Ok(expanded) => ids.extend(expanded),
                Err(e) if e.is_permanent() => userio::log::error!(
                    "sync-packfile-unexpandable",
                    manifest = page[i].id.to_string(),
                    host = page[i].host.id.to_string(),
                    idx = page[i].idx,
                    error = e.to_string()
                ),
                Err(e) => {
                    error!("failed to download packfile: {e:?}");
                    return Err(SyncError::RemoteRequestError {
                        msg: format!("{e:#}"),
                    });
                }
            }
        }

        Ok(ids)
    }

    #[instrument(level = "trace", skip_all, err)]
    pub async fn sync_remote(
        &self,
        operations: Vec<Operation>,
    ) -> Result<(u64, Vec<RecordId>), SyncError> {
        let mut uploaded = 0;
        let mut downloaded = Vec::new();

        let packfiles_enabled = matches!(
            self.session.client.caps().get_server::<PackfileCap>().await,
            Ok(Some(cap)) if cap.record_count > 0
        );

        // this can totally run in parallel, but lets get it working first
        for i in operations {
            match i {
                Operation::Upload {
                    series,
                    local,
                    remote,
                } => {
                    if series.tag == RecordTag::Packfile && !packfiles_enabled {
                        debug!(
                            "server does not advertise PackfileCap; skipping packfile {} upload \
                             op, loose history covers it",
                            series.tag
                        );
                        continue;
                    }
                    uploaded += self.sync_upload(&series, local, remote).await?;
                }

                Operation::Download { series, remote } => {
                    if series.tag == RecordTag::Packfile && !packfiles_enabled {
                        debug!(
                            "server does not advertise PackfileCap; skipping packfile {} download \
                             op, loose history covers it",
                            series.tag
                        );
                        continue;
                    }
                    let mut d = self.sync_download(&series, remote).await?;
                    downloaded.append(&mut d);
                }

                Operation::Noop { .. } => {}
            }
        }

        Ok((uploaded, downloaded))
    }

    /// Check whether the key can decrypt the synced data.
    pub async fn key_valid(&self) -> Option<SyncError> {
        let mut cached = self.key_check.lock().await;
        if let Some(verdict) = cached.as_ref() {
            return verdict.clone();
        }
        let verdict = self.session.check_encryption_key(self.key).await;
        *cached = Some(verdict.clone());
        verdict
    }

    /// Verify the key against an already-fetched `remote_index`.
    ///
    /// Subsequent calls to [`Self::key_valid`] will return whether the key is valid against this
    /// new `remote_index`.
    pub async fn key_valid_against(&self, remote_index: &RecordStatus) -> Option<SyncError> {
        let verdict = self.session.check_key_against_index(self.key, remote_index).await;
        *self.key_check.lock().await = Some(verdict.clone());
        verdict
    }

    /// Run a sync according to the session's [`SyncMode`]: diff local against remote, verify the
    /// key can read the remote, resolve the diff into operations, then apply them.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn sync(&self) -> Result<(u64, Vec<RecordId>), SyncError> {
        if self.session.mode == SyncMode::Off {
            return Err(SyncError::Disabled);
        }

        let (diff, remote_index) = self.session.diff().await?;

        if let Some(err) = self.key_valid_against(&remote_index).await {
            return Err(err);
        }

        let mut operations = SyncSession::operations(diff)?;
        match self.session.mode {
            SyncMode::Full => {}
            SyncMode::Upload => operations.retain(|op| !matches!(op, Operation::Download { .. })),
            SyncMode::Download => operations.retain(|op| !matches!(op, Operation::Upload { .. })),
            SyncMode::Off => unreachable!("checked above"),
        }
        self.sync_remote(operations).await
    }
}

#[cfg(test)]
mod tests {
    use atuin_domain::record::{Diff, HostId, RecordSeriesKey, RecordTag};
    use pretty_assertions::assert_eq;
    use rstest::rstest;
    use uuid::Uuid;

    use super::{Operation, SyncError, SyncSession};

    #[rstest]
    fn operations_order_uploads_before_downloads_and_manifests_before_history() {
        let series = |host, tag| RecordSeriesKey::new(HostId(Uuid::from_u128(host)), tag);
        let equal = series(1, RecordTag::Kv);
        let local_only = series(1, RecordTag::Script);
        let local_ahead = series(2, RecordTag::History);
        let remote_only = series(1, RecordTag::Packfile);
        let remote_ahead = series(1, RecordTag::History);
        let other_host = series(2, RecordTag::Kv);
        let diff = |series, local, remote| Diff {
            series,
            local,
            remote,
        };

        let operations = SyncSession::operations(vec![
            diff(other_host.clone(), None, Some(0)),
            diff(remote_ahead.clone(), Some(1), Some(2)),
            diff(local_ahead.clone(), Some(2), Some(0)),
            diff(remote_only.clone(), None, Some(3)),
            diff(local_only.clone(), Some(3), None),
            diff(equal.clone(), Some(1), Some(1)),
        ])
        .unwrap();

        assert_eq!(operations, vec![
            Operation::Noop { series: equal },
            Operation::Upload {
                series: local_only,
                local: 3,
                remote: None
            },
            Operation::Upload {
                series: local_ahead,
                local: 2,
                remote: Some(0)
            },
            Operation::Download {
                series: remote_only,
                remote: 3
            },
            Operation::Download {
                series: remote_ahead,
                remote: 2
            },
            Operation::Download {
                series: other_host,
                remote: 0
            },
        ]);
    }

    #[rstest]
    fn a_diff_without_either_head_is_invalid() {
        let result = SyncSession::operations(vec![Diff {
            series: RecordSeriesKey::new(HostId(Uuid::nil()), RecordTag::History),
            local: None,
            remote: None,
        }]);
        assert!(matches!(result, Err(SyncError::SyncLogicError { .. })));
    }

    /// reqwest's own message is only "error sending request for url (..)"; the reason it couldn't
    /// connect is further down the chain.
    #[rstest]
    #[tokio::test]
    async fn remote_error_keeps_the_connect_cause() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr: url::Url = format!("http://{}", listener.local_addr().unwrap()).parse().unwrap();
        drop(listener);

        let session = super::packfile_sync_tests::build_session(
            super::packfile_sync_tests::mock_client(&addr),
            super::packfile_sync_tests::memory_store().await,
        )
        .await;
        let err = session.record_status().await.unwrap_err().to_string();

        assert!(err.contains("tcp connect error"), "{err}");
    }
}

#[cfg(test)]
mod packfile_sync_tests {
    use std::collections::HashMap;

    use atuin_common::encryption::paseto_v4;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::caps::{CapServer, CapabilitiesCap};
    use atuin_domain::record::{
        DecryptedData, EncryptedData, Host, HostId, Record, RecordId, RecordVersion,
    };
    use rstest::*;
    use wiremock::matchers::{method, path, path_regex, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::api_client::{AuthToken, Client, caps_client_anonymous};
    use crate::packfile::record::PackManifestDataV1;
    use crate::packfile::{PackManifestRecordView, try_pack};
    use crate::record::sqlite_store::SqliteStore;
    use crate::settings::test_local_timeout;

    /// A single fixed encryption key. The specific bytes are arbitrary in these tests -- each one
    /// packs and unpacks with the same key -- so one shared value keeps setup uniform.
    #[fixture]
    pub(super) fn key() -> paseto_v4::Key {
        paseto_v4::Key::from([7u8; 32])
    }

    #[fixture]
    pub(super) async fn server() -> MockServer {
        MockServer::start().await
    }

    /// A [`Client`] pointed at a wiremock server, authenticated with a dummy token.
    pub(super) fn mock_client(addr: &url::Url) -> Client {
        let caps = caps_client_anonymous(addr, &HashMap::new()).unwrap();
        Client::new(
            addr.clone(),
            &AuthToken::Token("t".into()),
            std::time::Duration::from_secs(30),
            std::time::Duration::from_secs(30),
            &HashMap::new(),
            caps,
        )
        .unwrap()
    }

    /// A fresh in-memory record store.
    pub(super) async fn memory_store() -> SqliteStore {
        SqliteStore::in_memory(test_local_timeout()).await.unwrap()
    }

    /// Wrap a prebuilt client in a [`SyncSession`] for tests.
    pub(super) async fn build_session(client: Client, store: SqliteStore) -> SyncSession {
        SyncSession::builder()
            .store(store)
            .client_source(ClientSource::FromClient(client))
            .build()
            .connect()
            .await
            .unwrap()
    }

    pub(super) fn history_record(
        host: HostId,
        key: &paseto_v4::Key,
        idx: u64,
    ) -> Record<EncryptedData> {
        Record::builder()
            .host(Host::new(host))
            .version("v1".into())
            .tag(RecordTag::History)
            .idx(idx)
            .data(DecryptedData(format!("cmd {idx}").into_bytes()))
            .build()
            .encrypt(key)
    }

    pub(super) async fn seed_history(
        store: &SqliteStore,
        host: HostId,
        key: &paseto_v4::Key,
        count: u64,
    ) {
        for idx in 0..count {
            store.push(&history_record(host, key, idx)).await.unwrap();
        }
    }

    /// With only plaintext manifests on the server, there is nothing to sample for a key check.
    #[rstest]
    #[tokio::test]
    async fn check_encryption_key_ignores_plaintext_packfile_manifests(
        key: paseto_v4::Key,
        #[future(awt)] server: MockServer,
    ) {
        let series = RecordSeriesKey::new(HostId(uuid_v7()), RecordTag::Packfile);
        let remote_index = RecordStatus::from_points([(series, 0)]);

        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let addr: url::Url = server.uri().parse().unwrap();
        let client = mock_client(&addr);
        let session = build_session(client, memory_store().await).await;

        assert!(
            session.check_key_against_index(&key, &remote_index).await.is_none(),
            "a plaintext packfile manifest must not be treated as a wrong key"
        );
    }

    /// GUARD: excluding the packfile tag must not weaken real detection -- a genuinely wrong key
    /// against an encrypted history record must still surface as `WrongKey`.
    #[rstest]
    #[tokio::test]
    async fn check_encryption_key_still_detects_a_wrong_key_on_history(
        key: paseto_v4::Key,
        #[future] server: MockServer,
    ) {
        let host = HostId(uuid_v7());
        let store = memory_store().await;
        let rec = history_record(host, &key, 0);
        let remote_index = RecordStatus::from_points([(rec.series_key(), rec.idx)]);

        let server = server.await;
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .respond_with(ResponseTemplate::new(200).set_body_json(vec![rec]))
            .mount(&server)
            .await;
        let addr: url::Url = server.uri().parse().unwrap();
        let client = mock_client(&addr);

        let session = build_session(client, store).await;
        let wrong = paseto_v4::Key::from([9u8; 32]);
        let err = session.check_key_against_index(&wrong, &remote_index).await;
        assert!(matches!(err, Some(SyncError::WrongKey)), "expected WrongKey, got {err:?}");
    }

    #[rstest]
    #[case::one_record_after_a_hole(&[100_000])]
    #[case::records_on_both_sides_of_a_hole(&[0, 1, 5_000, 5_001])]
    #[tokio::test]
    async fn sync_upload_sends_each_record_once_across_holes(
        key: paseto_v4::Key,
        #[future] server: MockServer,
        #[case] indices: &[u64],
        #[values(1, 2, 3, 100)] page_size: u64,
    ) {
        let host = HostId(uuid_v7());
        let store = memory_store().await;
        for &idx in indices {
            let record = Record::builder()
                .host(Host::new(host))
                .version("v1".into())
                .tag(RecordTag::History)
                .idx(idx)
                .data(DecryptedData(format!("cmd {idx}").into_bytes()))
                .build()
                .encrypt(&key);
            store.push(&record).await.unwrap();
        }

        let server = server.await;
        Mock::given(method("POST"))
            .and(path("/api/v0/record"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let addr: url::Url = server.uri().parse().unwrap();
        let client = mock_client(&addr);

        let local = *indices.last().unwrap();
        let uploaded = build_session(client, store)
            .await
            .with_page_size(NonZeroU64::new(page_size).unwrap())
            .keyed(&key)
            .sync_upload(&RecordSeriesKey::new(host, RecordTag::History), local, None)
            .await
            .unwrap();
        assert_eq!(uploaded, u64::conv(indices.len()));

        let posted: Vec<u64> = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| {
                request.method.as_str() == "POST" && request.url.path() == "/api/v0/record"
            })
            .flat_map(|request| {
                request.body_json::<Vec<Record<EncryptedData>>>().unwrap().into_iter()
            })
            .map(|record| record.idx)
            .collect();
        assert_eq!(posted, indices);
    }

    #[rstest]
    #[tokio::test]
    async fn sync_download_does_not_underflow_when_local_head_exceeds_remote(
        key: paseto_v4::Key,
        #[future] server: MockServer,
    ) {
        let host = HostId(uuid_v7());

        // Local store already has HISTORY [0..=4] (head idx 4).
        let down = memory_store().await;
        seed_history(&down, host, &key, 5).await;

        let server = server.await;
        let addr: url::Url = server.uri().parse().unwrap();
        let client = mock_client(&addr);

        // remote (2) is BEHIND the live local head (4) -- must not underflow/panic.
        let got = build_session(client, down)
            .await
            .keyed(&key)
            .sync_download(&RecordSeriesKey::new(host, RecordTag::History), 2)
            .await
            .unwrap();
        assert!(got.is_empty(), "nothing to download when local head already exceeds remote");
    }

    /// Serve `records` split into pages of `serve_size`, keyed on the `start` query param
    /// (`idx >= start ORDER BY idx ASC LIMIT count`, dense). `serve_size` may be smaller than
    /// the client's page size to emulate a server that clamps `count`.
    async fn mount_paged_history(
        server: &MockServer,
        records: &[Record<EncryptedData>],
        serve_size: usize,
    ) {
        for start in (0..records.len()).step_by(serve_size) {
            let end = (start + serve_size).min(records.len());
            Mock::given(method("GET"))
                .and(path("/api/v0/record/next"))
                .and(query_param("tag", RecordTag::History.as_str()))
                .and(query_param("start", start.to_string()))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(records[start..end].to_vec()),
                )
                .mount(server)
                .await;
        }
        // Any start past the end -> empty.
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .and(query_param("tag", RecordTag::History.as_str()))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(Vec::<Record<EncryptedData>>::new()),
            )
            .mount(server)
            .await;
    }

    #[rstest]
    #[case::paginated(5, 2, 4)]
    // The server clamps pages to two records. Resume from the true end of the first page.
    #[case::short_page_recovery(6, 4, 5)]
    #[case::empty_server(0, 4, 9)]
    #[tokio::test]
    async fn sync_download_reassembles_loose_history(
        key: paseto_v4::Key,
        #[future] server: MockServer,
        #[case] count: u64,
        #[case] page_size: u64,
        #[case] remote: RecordIdx,
    ) {
        let host = HostId(uuid_v7());
        let series = RecordSeriesKey::new(host, RecordTag::History);
        let all: Vec<_> = (0..count).map(|idx| history_record(host, &key, idx)).collect();

        let server = server.await;
        mount_paged_history(&server, &all, 2).await;

        let down = memory_store().await;
        let addr: url::Url = server.uri().parse().unwrap();
        let client = mock_client(&addr);

        let returned = build_session(client, down.clone())
            .await
            .with_page_size(NonZeroU64::new(page_size).unwrap())
            .keyed(&key)
            .sync_download(&series, remote)
            .await
            .unwrap();

        assert_eq!(returned, all.iter().map(|record| record.id).collect::<Vec<_>>());
        assert_eq!(down.next(&series, 0, remote + 1).await.unwrap(), all);
    }

    /// Build `num_packs` contiguous packfiles of `per` history records each for a single host,
    /// returning every manifest paired with the blob a server would serve, plus all covered history
    /// ids in idx order.
    async fn packed_packfiles(
        key: &paseto_v4::Key,
        per: u64,
        num_packs: u64,
    ) -> (HostId, Vec<(Record<EncryptedData>, Vec<u8>)>, Vec<RecordId>) {
        let host = HostId(uuid_v7());
        let up = memory_store().await;
        seed_history(&up, host, key, per * num_packs).await;
        try_pack(
            &up,
            &RecordSeriesKey::new(host, RecordTag::History),
            Some(PackfileCap {
                version: 1,
                record_count: per,
            }),
        )
        .await
        .unwrap();

        let manifests =
            up.next(&RecordSeriesKey::new(host, RecordTag::Packfile), 0, num_packs).await.unwrap();
        assert_eq!(
            u64::conv(manifests.len()),
            num_packs,
            "fixture expects exactly one manifest per pack"
        );

        let mut packs = Vec::new();
        for manifest in &manifests {
            let view = PackManifestRecordView::new(manifest).unwrap();
            let (blob, _ids) = view.pack_records(&up, key.clone()).await.unwrap();
            packs.push((manifest.clone(), blob));
        }

        let history_ids: Vec<RecordId> = up
            .next(&RecordSeriesKey::new(host, RecordTag::History), 0, per * num_packs)
            .await
            .unwrap()
            .iter()
            .map(|record| record.id)
            .collect();

        (host, packs, history_ids)
    }

    /// Mount `/api/v0/packfiles/{id}` -> a per-manifest download URL, and that URL -> the blob, for
    /// each pack. Each gets a distinct download path so the batch fetches don't alias.
    async fn mount_packfile_blobs(server: &MockServer, packs: &[(Record<EncryptedData>, Vec<u8>)]) {
        for (i, (manifest, blob)) in packs.iter().enumerate() {
            let download_path = format!("/download/{i}");
            Mock::given(method("GET"))
                .and(path(format!("/api/v0/packfiles/{}", manifest.id.0)))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "download_url": format!("{}{}", server.uri(), download_path) })))
                .mount(server)
                .await;
            Mock::given(method("GET"))
                .and(path(download_path))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(blob.clone()))
                .mount(server)
                .await;
        }
    }

    #[rstest]
    #[case::batch(false)]
    #[case::batch_with_poison(true)]
    #[tokio::test]
    async fn sync_download_expands_packfiles(
        key: paseto_v4::Key,
        #[future] server: MockServer,
        #[case] poison: bool,
    ) {
        let num_packs = 2;
        let (host, packs, history_ids) = packed_packfiles(&key, 3, num_packs).await;
        let total = num_packs * 3;

        let mut page: Vec<Record<EncryptedData>> = packs.iter().map(|(m, _)| m.clone()).collect();
        if poison {
            page.push(
                Record::builder()
                    .host(Host::new(host))
                    .version(RecordVersion::V1)
                    .tag(RecordTag::Packfile)
                    .idx(num_packs)
                    .data(EncryptedData {
                        raw: "001{not json".into(),
                        cek: String::new(),
                    })
                    .build(),
            );
        }

        let server = server.await;
        let remote = page.last().unwrap().idx;
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .and(query_param("tag", RecordTag::Packfile.as_str()))
            .and(query_param("start", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json(page))
            .mount(&server)
            .await;
        mount_packfile_blobs(&server, &packs).await;

        let down = memory_store().await;
        let addr: url::Url = server.uri().parse().unwrap();
        let client = mock_client(&addr);

        let returned = build_session(client, down.clone())
            .await
            .keyed(&key)
            .sync_download(&RecordSeriesKey::new(host, RecordTag::Packfile), remote)
            .await
            .expect("a permanent per-manifest failure must not fail the tick");

        for (manifest, _) in &packs {
            assert!(down.contains(manifest.id).await.unwrap());
        }
        let history =
            down.next(&RecordSeriesKey::new(host, RecordTag::History), 0, total).await.unwrap();
        assert_eq!(u64::conv(history.len()), total, "all covered history must be populated");
        assert_eq!(history[0].clone().decrypt(&key).unwrap().data.0, b"cmd 0");
        for id in &history_ids {
            assert!(
                returned.contains(id),
                "expanded history id {id:?} must be returned for indexing"
            );
        }
    }

    /// A synthetic prepared-blob item; `upload_packfiles` never inspects the contents, only ships
    /// them, so real packing isn't needed to exercise the batching.
    fn packed_item() -> PackedPackfile {
        PackedPackfile {
            manifest_id: RecordId(uuid_v7()),
            records: vec![RecordId(uuid_v7())],
            blob: vec![1, 2, 3],
        }
    }

    /// A client pointed at a dead address with short timeouts, for the paths that must not reach the
    /// network (already-local skips, parse failures) or that exercise a transport fault.
    fn dead_client() -> Client {
        let addr: url::Url = "http://127.0.0.1:1/".parse().unwrap();
        let caps = caps_client_anonymous(&addr, &HashMap::new()).unwrap();
        Client::new(
            addr,
            &AuthToken::Token("t".into()),
            std::time::Duration::from_secs(1),
            std::time::Duration::from_secs(1),
            &HashMap::new(),
            caps,
        )
        .unwrap()
    }

    /// Building the view rejects an inverted plaintext range (`start_idx > end_idx`) -- the
    /// precondition every pack/download caller relies on, so the covered-record count never
    /// underflows and no upload or fetch runs.
    #[rstest]
    #[case::adjacent(6, 5)]
    #[case::extreme(u64::MAX, 0)]
    fn an_inverted_range_is_rejected_when_building_the_view(
        #[case] start_idx: u64,
        #[case] end_idx: u64,
    ) {
        let host = HostId(uuid_v7());
        // The packer never emits an inverted range, so craft the manifest directly.
        let data = PackManifestDataV1 {
            host,
            tag: RecordTag::History,
            start_idx,
            end_idx,
        }
        .encode()
        .unwrap();
        let manifest = Record::builder()
            .host(Host::new(host))
            .version(RecordVersion::V1)
            .tag(RecordTag::Packfile)
            .idx(0)
            .data(data)
            .build();

        assert!(
            PackManifestRecordView::new(&manifest).is_err(),
            "inverted manifest range must be rejected, not underflow the count"
        );
    }

    #[rstest]
    #[tokio::test]
    async fn upload_packfiles_transfers_every_item() {
        // Two items each drive create -> put -> confirm exactly once (asserted via `.expect(2)`), so
        // the batching visits every item rather than stopping at the first.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v0/packfiles"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "upload_url": format!("{}/upload/abc", server.uri()),
            })))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("PUT"))
            .and(path("/upload/abc"))
            .respond_with(ResponseTemplate::new(200))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path_regex(r"^/api/v0/packfiles/[^/]+/confirm$"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "status": "confirmed" })),
            )
            .expect(2)
            .mount(&server)
            .await;

        let addr: url::Url = server.uri().parse().unwrap();
        let client = mock_client(&addr);
        client
            .upload_packfiles(futures::stream::iter([
                Ok::<_, eyre::Report>(packed_item()),
                Ok(packed_item()),
            ]))
            .await
            .unwrap();
    }

    /// When the covered range is already local, `download_packed` skips the fetch entirely (dead
    /// address proves no network call) but still returns the covered ids so the id-driven
    /// history.db rebuild can re-index them.
    #[rstest]
    #[tokio::test]
    async fn download_packed_returns_range_ids_when_already_local(key: paseto_v4::Key) {
        let (host, packs, _) = packed_packfiles(&key, 5, 1).await;
        let manifest = &packs[0].0;

        let down = memory_store().await;
        seed_history(&down, host, &key, 5).await;
        let expected_ids: Vec<RecordId> = down
            .next(&RecordSeriesKey::new(host, RecordTag::History), 0, 5)
            .await
            .unwrap()
            .iter()
            .map(|record| record.id)
            .collect();

        let ids = build_session(dead_client(), down)
            .await
            .keyed(&key)
            .download_packed(manifest)
            .await
            .unwrap();
        assert_eq!(ids, expected_ids, "range already local -> covered ids returned anyway");
    }

    /// REGRESSION: `expand_manifests` expands a page's manifests concurrently, so a manifest
    /// covering a *higher* range can commit its history before a *lower* manifest runs its
    /// already-local check. The lower manifest must NOT read the raised store head as proof its
    /// own range is present -- its range can still be an unfilled hole below the head, and it must
    /// download and fill it. The old head-index test (`last().idx >= end - 1`) got this wrong and
    /// silently dropped the lower range ("packfiles not unpacking"); the `count_in` check does not.
    #[rstest]
    #[tokio::test]
    async fn download_packed_fills_a_hole_a_higher_range_masks(
        key: paseto_v4::Key,
        #[future] server: MockServer,
    ) {
        let (host, packs, covered_ids) = packed_packfiles(&key, 3, 1).await;
        let down = memory_store().await;
        for idx in 3..6 {
            down.push(&history_record(host, &key, idx)).await.unwrap();
        }

        let server = server.await;
        mount_packfile_blobs(&server, &packs).await;
        let addr: url::Url = server.uri().parse().unwrap();

        let returned = build_session(mock_client(&addr), down.clone())
            .await
            .keyed(&key)
            .download_packed(&packs[0].0)
            .await
            .unwrap();

        assert_eq!(returned, covered_ids, "the covered range's ids must be returned");
        let history =
            down.next(&RecordSeriesKey::new(host, RecordTag::History), 0, 6).await.unwrap();
        assert_eq!(history.len(), 6, "the masked hole (idx 0..=2) must be filled, not skipped");
        assert_eq!(history[0].clone().decrypt(&key).unwrap().data.0, b"cmd 0");
    }

    /// A malformed manifest fails permanently, so a batch can skip it and keep going.
    #[rstest]
    #[case::unknown_version(|_| EncryptedData { raw: "999{}".into(), cek: String::new() })]
    #[case::malformed_body(|_| EncryptedData { raw: "001{not json".into(), cek: String::new() })]
    #[case::inverted_range(|host| PackManifestDataV1 {
        tag: RecordTag::History,
        host,
        start_idx: 100,
        end_idx: 5,
    }.encode().unwrap())]
    #[tokio::test]
    async fn a_malformed_manifest_is_classified_permanent(
        key: paseto_v4::Key,
        #[case] bad_data: impl FnOnce(HostId) -> EncryptedData,
    ) {
        let host = HostId(uuid_v7());
        let bad = Record::builder()
            .host(Host::new(host))
            .version(RecordVersion::V1)
            .tag(RecordTag::Packfile)
            .idx(0)
            .data(bad_data(host))
            .build();

        let err = build_session(dead_client(), memory_store().await)
            .await
            .keyed(&key)
            .download_packed(&bad)
            .await
            .expect_err("a malformed manifest must not expand");
        assert!(
            err.is_permanent(),
            "the caller must skip this manifest, not fail the tick: {err:?}"
        );
    }

    /// GUARD: a TRANSIENT fault (connection-refused packfile GET) surfaces as `Api` and is NOT
    /// permanent, so it propagates and fails the tick rather than being masked as a per-manifest
    /// skip.
    #[rstest]
    #[tokio::test]
    async fn a_transport_failure_is_not_permanent(key: paseto_v4::Key) {
        let host = HostId(uuid_v7());
        // A valid manifest over a non-empty range, so a fresh store reaches the packfile fetch.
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
                    end_idx: 2,
                }
                .encode()
                .unwrap(),
            )
            .build();

        let result = build_session(dead_client(), memory_store().await)
            .await
            .keyed(&key)
            .download_packed(&manifest)
            .await;
        assert!(
            matches!(result, Err(PackfileDownloadError::Api(_))),
            "a transient transport fault must surface as Api: {result:?}"
        );
        assert!(
            !result.unwrap_err().is_permanent(),
            "a transient transport fault must propagate, not be skipped"
        );
    }

    fn caps_with_packfiles(records: Option<u64>) -> String {
        let mut caps = CapServer::new().add(CapabilitiesCap { version: 1 }).unwrap();
        if let Some(record_count) = records {
            caps = caps
                .add(PackfileCap {
                    version: 1,
                    record_count,
                })
                .unwrap();
        }
        caps.body().to_owned()
    }

    #[rstest]
    #[case::advertised(Some(caps_with_packfiles(Some(500))), true)]
    #[case::disabled(Some(caps_with_packfiles(Some(0))), false)]
    #[case::absent(Some(caps_with_packfiles(None)), false)]
    #[case::not_fetched(None, false)]
    #[case::malformed(Some(serde_json::json!({
        "version": "x",
        "capabilities": { "sh.atuin.server/records.packfile": { "unexpected": true } }
    }).to_string()), false)]
    #[tokio::test]
    async fn loose_history_starts_after_any_records_downloaded_as_a_packfile(
        key: paseto_v4::Key,
        #[future(awt)] server: MockServer,
        #[case] caps: Option<String>,
        #[case] enabled: bool,
    ) {
        if let Some(body) = caps {
            Mock::given(method("GET"))
                .and(path("/api/v0/capabilities"))
                .respond_with(ResponseTemplate::new(200).set_body_string(body))
                .mount(&server)
                .await;
        }

        let (host, packs, packed_ids) = packed_packfiles(&key, 3, 1).await;
        let manifest = &packs[0].0;
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .and(query_param("tag", RecordTag::Packfile.as_str()))
            .and(query_param("start", "0"))
            .respond_with(ResponseTemplate::new(200).set_body_json([manifest]))
            .expect(u64::from(enabled))
            .mount(&server)
            .await;
        if enabled {
            mount_packfile_blobs(&server, &packs).await;
        } else {
            Mock::given(path_regex(r"^/api/v0/packfiles"))
                .respond_with(ResponseTemplate::new(404))
                .expect(0)
                .mount(&server)
                .await;
        }

        // The pack covers 0..3. Record 3 must arrive loose even when packs are enabled.
        let start = if enabled {
            3
        } else {
            0
        };
        let loose: Vec<_> = (start..4).map(|idx| history_record(host, &key, idx)).collect();
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .and(query_param("tag", RecordTag::History.as_str()))
            .and(query_param("start", start.to_string()))
            .respond_with(ResponseTemplate::new(200).set_body_json(&loose))
            .expect(1)
            .mount(&server)
            .await;

        let history = RecordSeriesKey::new(host, RecordTag::History);
        let down = memory_store().await;
        let addr = server.uri().parse().unwrap();
        let session = build_session(mock_client(&addr), down.clone()).await;
        let (_, returned) = session
            .keyed(&key)
            .sync_remote(vec![
                Operation::Download {
                    series: manifest.series_key(),
                    remote: manifest.idx,
                },
                Operation::Download {
                    series: history.clone(),
                    remote: 3,
                },
            ])
            .await
            .unwrap();

        assert_eq!(down.contains(manifest.id).await.unwrap(), enabled);
        let mut expected = if enabled {
            packed_ids
        } else {
            Vec::new()
        };
        expected.extend(loose.iter().map(|record| record.id));
        let stored = down.next(&history, 0, 4).await.unwrap();
        assert_eq!(stored.iter().map(|record| record.id).collect::<Vec<_>>(), expected);
        assert!(expected.iter().all(|id| returned.contains(id)));
        assert_eq!(stored[0].clone().decrypt(&key).unwrap().data.0, b"cmd 0");
    }
}

#[cfg(test)]
mod page_size_tests {
    use std::num::NonZeroU64;

    use atuin_domain::caps::{CapServer, CapabilitiesCap, PageSizeCap};
    use rstest::rstest;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::DEFAULT_PAGE_SIZE;
    use super::packfile_sync_tests::{build_session, memory_store, mock_client, server};

    async fn mount_caps(server: &MockServer, advertised: Option<u64>) {
        let mut caps = CapServer::new().add(CapabilitiesCap { version: 1 }).unwrap();
        if let Some(page_size) = advertised {
            caps = caps
                .add(PageSizeCap {
                    version: 1,
                    page_size,
                })
                .unwrap();
        }
        Mock::given(method("GET"))
            .and(path("/api/v0/capabilities"))
            .respond_with(ResponseTemplate::new(200).set_body_string(caps.body().to_owned()))
            .mount(server)
            .await;
    }

    #[rstest]
    #[case::advertised(Some(250), NonZeroU64::new(250).unwrap())]
    #[case::absent(None, DEFAULT_PAGE_SIZE)]
    #[case::zero_falls_back(Some(0), DEFAULT_PAGE_SIZE)]
    #[tokio::test]
    async fn get_page_size_negotiates_from_capabilities(
        #[future] server: MockServer,
        #[case] advertised: Option<u64>,
        #[case] expected: NonZeroU64,
    ) {
        let server = server.await;
        mount_caps(&server, advertised).await;

        let addr: url::Url = server.uri().parse().unwrap();
        let session = build_session(mock_client(&addr), memory_store().await).await;

        assert_eq!(session.get_page_size().await, expected);
    }

    #[rstest]
    #[tokio::test]
    async fn with_page_size_overrides_negotiation(#[future] server: MockServer) {
        let server = server.await;
        mount_caps(&server, Some(250)).await;

        let addr: url::Url = server.uri().parse().unwrap();
        let session = build_session(mock_client(&addr), memory_store().await)
            .await
            .with_page_size(NonZeroU64::new(7).unwrap());

        assert_eq!(session.get_page_size().await, NonZeroU64::new(7).unwrap());
    }
}

#[cfg(test)]
mod sync_mode_tests {
    use atuin_common::encryption::paseto_v4;
    use atuin_common::utils::uuid_v7;
    use atuin_domain::record::{HostId, RecordSeriesKey, RecordStatus, RecordTag};
    use rstest::rstest;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::packfile_sync_tests::{
        build_session, history_record, key, memory_store, mock_client, seed_history,
    };
    use super::{SyncError, SyncMode};

    #[rstest]
    #[case::full(SyncMode::Full, 2, 2)]
    #[case::upload(SyncMode::Upload, 2, 0)]
    #[case::download(SyncMode::Download, 0, 2)]
    #[tokio::test]
    async fn sync_respects_mode(
        key: paseto_v4::Key,
        #[case] mode: SyncMode,
        #[case] expected_uploaded: u64,
        #[case] expected_downloaded: usize,
    ) {
        let local_host = HostId(uuid_v7());
        let remote_host = HostId(uuid_v7());

        let local_store = memory_store().await;
        seed_history(&local_store, local_host, &key, 2).await;

        let remote_0 = history_record(remote_host, &key, 0);
        let remote_1 = history_record(remote_host, &key, 1);
        let remote_status = RecordStatus::from_points([(remote_1.series_key(), remote_1.idx)]);

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/record"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Atuin-Version", env!("CARGO_PKG_VERSION"))
                    .set_body_json(&remote_status),
            )
            .expect(1)
            .mount(&server)
            .await;
        // Key check requests count=1; downloading the two remote records requests count=2.
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .and(query_param("count", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(vec![remote_0.clone()]))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .and(query_param("count", "2"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(vec![remote_0.clone(), remote_1.clone()]),
            )
            .expect(u64::from(expected_downloaded > 0))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v0/record"))
            .respond_with(ResponseTemplate::new(200))
            .expect(u64::from(expected_uploaded > 0))
            .mount(&server)
            .await;

        let addr: url::Url = server.uri().parse().unwrap();
        let session = build_session(mock_client(&addr), local_store.clone()).await.with_mode(mode);

        let (uploaded, downloaded) = session.keyed(&key).sync().await.unwrap();
        assert_eq!(uploaded, expected_uploaded);
        assert_eq!(downloaded.len(), expected_downloaded);

        let remote_series = RecordSeriesKey::new(remote_host, RecordTag::History);
        assert_eq!(
            local_store.last(&remote_series).await.unwrap().is_some(),
            expected_downloaded > 0
        );
    }

    #[rstest]
    #[tokio::test]
    async fn sync_mode_off_refuses_to_sync(key: paseto_v4::Key) {
        let server = MockServer::start().await;
        let addr: url::Url = server.uri().parse().unwrap();
        let session =
            build_session(mock_client(&addr), memory_store().await).await.with_mode(SyncMode::Off);

        let err = session.keyed(&key).sync().await.unwrap_err();
        assert!(matches!(err, SyncError::Disabled), "expected Disabled, got {err:?}");
    }

    #[rstest]
    #[case::matching_key(false)]
    #[case::wrong_key(true)]
    #[tokio::test]
    async fn sync_fetches_status_and_key_sample_once(
        key: paseto_v4::Key,
        #[case] use_wrong_key: bool,
    ) {
        let host = HostId(uuid_v7());
        let local_store = memory_store().await;
        seed_history(&local_store, host, &key, 1).await;
        let record =
            local_store.next(&RecordSeriesKey::new(host, RecordTag::History), 0, 1).await.unwrap()
                [0]
            .clone();

        let mut tags = HashMap::new();
        tags.insert(RecordTag::History, 0);
        let mut hosts = HashMap::new();
        hosts.insert(host, tags);
        let remote_status = RecordStatus { hosts };

        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v0/record"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("Atuin-Version", env!("CARGO_PKG_VERSION"))
                    .set_body_json(&remote_status),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v0/record/next"))
            .and(query_param("count", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(vec![record]))
            .expect(1)
            .mount(&server)
            .await;

        let addr: url::Url = server.uri().parse().unwrap();
        let session = build_session(mock_client(&addr), local_store).await;
        let sync_key = if use_wrong_key {
            paseto_v4::Key::from([9u8; 32])
        } else {
            key
        };

        let result = session.keyed(&sync_key).sync().await;
        if use_wrong_key {
            assert!(
                matches!(result, Err(SyncError::WrongKey)),
                "expected WrongKey, got {result:?}"
            );
        } else {
            let (uploaded, downloaded) = result.unwrap();
            assert_eq!(uploaded, 0);
            assert!(downloaded.is_empty());
        }

        let requests = server.received_requests().await.unwrap();
        let status_hits = requests
            .iter()
            .filter(|r| r.method.as_str() == "GET" && r.url.path() == "/api/v0/record")
            .count();
        let next_hits = requests
            .iter()
            .filter(|r| r.method.as_str() == "GET" && r.url.path() == "/api/v0/record/next")
            .count();
        assert_eq!(status_hits, 1, "expected 1 GET /api/v0/record, got {status_hits}");
        assert_eq!(next_hits, 1, "expected 1 GET /api/v0/record/next, got {next_hits}");
    }
}
