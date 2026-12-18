//! Packfile downloads: expanding manifests, fetching and unpacking packfiles, and applying
//! them.

use std::future::Future;
use std::ops::RangeInclusive;

use atuin_common::encryption::paseto_v4;
use atuin_common::userio;
use atuin_domain::caps::PackfileCap;
use atuin_domain::record::{
    EncryptedData, Record, RecordId, RecordIdx, RecordSeriesKey, RecordTag,
};
use eyre::Result;
use futures::{Stream, StreamExt, TryStreamExt, stream};
use tracing::instrument;

use super::error::{PackfileDownloadError, SyncError};
use super::tag::{TagDownload, TagUpload};
use super::{Keyed, MAX_CONCURRENT_PACKS, SyncOutcome, TagContext};
use crate::history::live_changes::LiveHistoryChanges;
use crate::history::store::{SyncedHistoryEntry, SyncedHistoryOutcome, apply_synced_history_page};
use crate::packfile::PackedPackfile;
use crate::packfile::record::{
    PackManifestData, PackManifestDataV1, PackManifestRecordView, StoredPackfileManifest,
    SyncedPackfileManifest, apply_synced_packfile_manifests, page_manifests_for_upload,
};
use crate::record::classify::{SkipReason, SkippedRecord};
use crate::record::sqlite_store::{RecordMeta, SqliteStore};

/// How many packfile blobs to download concurrently within a single page. (Uploads are batched by
/// [`Client::upload_packfiles`](crate::api_client::Client::upload_packfiles).)
const MAX_CONCURRENT_PACKFILE_TRANSFERS: usize = 16;

#[derive(Debug)]
pub(super) struct DownloadedPackfile {
    manifest: PackManifestDataV1,
    pub(super) history: SyncedHistoryOutcome,
}

enum UnpackedPackfile {
    AlreadyLocal {
        manifest: PackManifestDataV1,
        stored_ids: Vec<RecordId>,
    },
    Decoded {
        manifest: PackManifestDataV1,
        entries: Vec<SyncedHistoryEntry>,
    },
}

struct ManifestDownload {
    manifest: Record<EncryptedData>,
    result: Result<UnpackedPackfile, PackfileDownloadError>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PackfileMode {
    Enabled,
    Disabled,
}

impl Keyed<'_> {
    #[instrument(level = "trace", skip_all, fields(id = ?manifest.id), err)]
    async fn fetch_and_unpack_packfile(
        &self,
        manifest: &Record<EncryptedData>,
    ) -> Result<UnpackedPackfile, PackfileDownloadError> {
        let view = PackManifestRecordView::new(manifest)?;
        let store = &self.session.store;

        // Skip only if this manifest's whole covered range is already present locally.
        let range = view.range();
        let history_series = RecordSeriesKey::new(view.record.host.id, RecordTag::History);
        let present =
            store.count_in(&history_series, &range).await.map_err(PackfileDownloadError::Store)?;
        if present == range.end - range.start {
            let count = range.end - range.start;
            let existing = store
                .next_meta(&history_series, range.start, count)
                .await
                .map_err(PackfileDownloadError::Store)?;
            let stored_ids = existing
                .into_iter()
                .take_while(|meta| meta.idx < range.end)
                .map(|meta| meta.id)
                .collect();
            let PackManifestData::V1(manifest_data) = view.manifest;
            return Ok(UnpackedPackfile::AlreadyLocal {
                manifest: manifest_data,
                stored_ids,
            });
        }

        let blob = self
            .session
            .client
            .download_packfile(view.record.id)
            .await
            .map_err(PackfileDownloadError::Api)?;

        let entries = view.unpack_history_entries(blob, self.key.clone()).await?;
        let PackManifestData::V1(manifest_data) = view.manifest;
        Ok(UnpackedPackfile::Decoded {
            manifest: manifest_data,
            entries,
        })
    }

    async fn apply_unpacked_packfile(
        &self,
        unpacked: UnpackedPackfile,
    ) -> Result<DownloadedPackfile, PackfileDownloadError> {
        match unpacked {
            UnpackedPackfile::AlreadyLocal {
                manifest,
                stored_ids,
            } => Ok(DownloadedPackfile {
                manifest,
                history: SyncedHistoryOutcome {
                    stored_ids,
                    live_changes: LiveHistoryChanges::default(),
                },
            }),
            UnpackedPackfile::Decoded { manifest, entries } => {
                let history = apply_synced_history_page(&self.session.store, entries)
                    .await
                    .map_err(PackfileDownloadError::Store)?;
                Ok(DownloadedPackfile { manifest, history })
            }
        }
    }

    #[cfg(test)]
    pub(super) async fn download_packed(
        &self,
        manifest: &Record<EncryptedData>,
    ) -> Result<DownloadedPackfile, PackfileDownloadError> {
        let unpacked = self.fetch_and_unpack_packfile(manifest).await?;
        self.apply_unpacked_packfile(unpacked).await
    }

    /// Expands every packfile manifest in `page` and commits the history that each manifest covers
    /// into the local store.
    ///
    /// Each committed manifest's stored ids and affected history commands are merged into
    /// `outcome` immediately so that callers observe committed history even if a later manifest
    /// fails. A manifest that fails with a permanent error is returned as
    /// [`SyncedPackfileManifest::Skipped`].
    #[instrument(level = "trace", skip_all, fields(count = page.len()), err)]
    pub(super) async fn expand_manifests(
        &self,
        page: Vec<Record<EncryptedData>>,
        outcome: &mut SyncOutcome,
    ) -> Result<Vec<SyncedPackfileManifest>, SyncError> {
        let mut manifest_entries = Vec::with_capacity(page.len());

        // Fetch and unpack blobs concurrently without writing to SQLite so that stopping on a
        // transient error never drops a concurrently committed manifest's outcome.
        let mut downloads = stream::iter(page)
            .map(|manifest| async move {
                let result = self.fetch_and_unpack_packfile(&manifest).await;
                ManifestDownload { manifest, result }
            })
            .buffered(MAX_CONCURRENT_PACKFILE_TRANSFERS);

        while let Some(ManifestDownload { manifest, result }) = downloads.next().await {
            let applied = match result {
                Ok(unpacked) => self.apply_unpacked_packfile(unpacked).await,
                Err(err) => Err(err),
            };
            match applied {
                Ok(DownloadedPackfile {
                    manifest: manifest_data,
                    history,
                }) => {
                    outcome.downloaded.extend(history.stored_ids);
                    outcome.history_changes.extend(history.live_changes);
                    manifest_entries.push(SyncedPackfileManifest::Decoded {
                        meta: RecordMeta::from_owned_record(manifest),
                        manifest: manifest_data,
                    });
                }
                Err(e) => {
                    let Some(reason) = e.skip_reason() else {
                        error!("failed to download packfile: {e:?}");
                        return Err(match e {
                            PackfileDownloadError::Store(_) => SyncError::local(e),
                            _ => SyncError::remote(e),
                        });
                    };
                    if reason == SkipReason::Corrupt {
                        userio::log::error!(
                            "sync-packfile-unexpandable",
                            manifest = manifest.id.to_string(),
                            host = manifest.host.id.to_string(),
                            idx = manifest.idx,
                            error = e.to_string()
                        );
                    }
                    manifest_entries.push(SyncedPackfileManifest::Skipped(
                        SkippedRecord::from_owned_record(manifest, reason),
                    ));
                }
            }
        }

        Ok(manifest_entries)
    }

    pub(super) async fn packfile_mode(&self) -> PackfileMode {
        match self.session.client.caps().get_server::<PackfileCap>().await {
            Ok(Some(cap)) if cap.record_count > 0 => PackfileMode::Enabled,
            _ => PackfileMode::Disabled,
        }
    }
}

/// Packfile manifests, which carry the history that their packfile blobs pack.
pub struct Packfiles;

impl TagUpload for Packfiles {
    type Stored = StoredPackfileManifest;

    async fn page(
        &self,
        ctx: &TagContext<'_>,
        series: &RecordSeriesKey,
        range: RangeInclusive<RecordIdx>,
        limit: u64,
    ) -> Result<Vec<Self::Stored>, SyncError> {
        page_manifests_for_upload(ctx.store(), series, range, limit).await.map_err(|e| {
            error!("failed to read packfile upload page: {e:?}");
            SyncError::local(e)
        })
    }

    fn idx(stored: &Self::Stored) -> RecordIdx {
        stored.idx()
    }

    /// Packs and uploads the packfile blob of each manifest, so that the server holds a
    /// manifest's history before it holds the manifest.
    async fn prepare_upload(
        &self,
        ctx: &TagContext<'_>,
        mut page: Vec<Self::Stored>,
    ) -> Result<Vec<Record<EncryptedData>>, SyncError> {
        page.retain(|manifest| !manifest.is_skipped());
        if page.is_empty() {
            return Ok(Vec::new());
        }

        let store = ctx.store();
        let packed: Vec<PackedPackfile> = pack_manifests(&page, store, ctx.key())
            .buffered(MAX_CONCURRENT_PACKS)
            .try_filter_map(|packed| futures::future::ready(Ok(packed)))
            .try_collect()
            .await
            .map_err(|e| {
                error!("failed to pack packfile: {e}");
                SyncError::local(e)
            })?;

        ctx.keyed
            .session
            .client
            .upload_packfiles(stream::iter(packed.into_iter().map(Ok::<_, eyre::Report>)))
            .await
            .map_err(|e| {
                error!("failed to upload packfile: {e}");
                SyncError::remote(e)
            })?;

        page.into_iter()
            .filter_map(|manifest| manifest.into_wire_record().transpose())
            .collect::<Result<Vec<_>>>()
            .map_err(|e| {
                error!("failed to encode packfile upload page: {e:?}");
                SyncError::local(e)
            })
    }
}

/// Returns a stream of the futures that pack each of `manifests`.
fn pack_manifests<'a>(
    manifests: &'a [StoredPackfileManifest],
    store: &'a SqliteStore,
    key: &'a paseto_v4::Key,
) -> impl Stream<Item = impl Future<Output = Result<Option<PackedPackfile>>> + Send + 'a> + Send + 'a
{
    stream::iter(manifests).map(move |manifest| manifest.pack(store, key.clone()))
}

impl TagDownload for Packfiles {
    type Entry = SyncedPackfileManifest;

    /// Downloads and stores the history of each manifest, so that a stored manifest always has
    /// its history.
    async fn decode_page(
        &self,
        ctx: &TagContext<'_>,
        page: Vec<Record<EncryptedData>>,
        outcome: &mut SyncOutcome,
    ) -> Result<Vec<Self::Entry>, SyncError> {
        ctx.keyed.expand_manifests(page, outcome).await
    }

    async fn apply(
        &self,
        ctx: &TagContext<'_>,
        entries: Vec<Self::Entry>,
        outcome: &mut SyncOutcome,
    ) -> Result<(), SyncError> {
        let manifest_ids = apply_synced_packfile_manifests(ctx.store(), entries)
            .await
            .map_err(SyncError::local)?;
        outcome.downloaded.extend(manifest_ids);
        Ok(())
    }
}
