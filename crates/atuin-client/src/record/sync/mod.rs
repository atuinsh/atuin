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
//!
//! [`Record`]: atuin_domain::record::Record
use std::num::NonZeroU64;
use std::ops::RangeInclusive;

use atuin_common::encryption::paseto_v4;
use atuin_common::range::{Chunks, RangeExt};
use atuin_common::userio;
use atuin_domain::caps::PageSizeCap;
use atuin_domain::record::{Diff, RecordId, RecordIdx, RecordSeriesKey, RecordStatus, RecordTag};
use eyre::Result;
use futures::FutureExt;
use indicatif::ProgressBar;
use tracing::instrument;

use self::packfile::PackfileMode;
use super::sqlite_store::{SmallTags, SqliteStore};
#[cfg(feature = "ai")]
use crate::ai_session::Threads;
use crate::api_client::Client;
use crate::history::live_changes::LiveHistoryChanges;
use crate::history::store::LooseHistory;
use crate::settings::SyncMode;

mod builder;
mod error;
mod key_check;
mod operations;
mod packfile;
mod scope;
mod tag;
#[cfg(test)]
mod tests;

pub use builder::{ClientSource, SyncSessionBuilder, SyncSessionInit};

pub use self::error::SyncError;
use self::operations::Operation;
pub use self::scope::{ForcePullRefusal, PullError, PullScope, PushError, PushScope};
pub(crate) use self::tag::{TagDownload, TagUpload, decode_in_parallel, encrypt_in_parallel};

/// How many packfile manifests to pack concurrently before handing a page's blobs to the client.
const MAX_CONCURRENT_PACKS: usize = 16;

/// Records requested per sync page unless overridden with [`SyncSession::with_page_size`].
pub const DEFAULT_PAGE_SIZE: NonZeroU64 = NonZeroU64::new(100).unwrap();

/// Summary of records transferred and live history changes made by a sync pass.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncOutcome {
    pub uploaded: u64,
    pub downloaded: Vec<RecordId>,
    pub history_changes: LiveHistoryChanges,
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

/// A [`SyncSession`] paired with an encryption key for operations that encrypt or decrypt.
/// Obtained from [`SyncSession::keyed`].
pub struct Keyed<'k> {
    session: &'k SyncSession,
    key: &'k paseto_v4::Key,
}

/// The parts of a [`Keyed`] that the steps of one tag can use.
pub(crate) struct TagContext<'a> {
    keyed: &'a Keyed<'a>,
}

impl TagContext<'_> {
    /// Returns the record store that the sync reads from and writes to.
    pub fn store(&self) -> &SqliteStore {
        &self.keyed.session.store
    }

    /// Returns the key that encrypts and decrypts records.
    pub fn key(&self) -> &paseto_v4::Key {
        self.keyed.key
    }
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

    /// Pairs this session with an encryption `key` for operations that encrypt or decrypt.
    #[must_use]
    pub const fn keyed<'k>(&'k self, key: &'k paseto_v4::Key) -> Keyed<'k> {
        Keyed { session: self, key }
    }

    /// Fetch the remote's record status index.
    #[instrument(level = "trace", skip_all, err)]
    pub async fn record_status(&self) -> Result<RecordStatus, SyncError> {
        self.client.record_status().await.map_err(SyncError::remote)
    }

    /// Returns [`SyncError::LegacyDataPending`] if records of an earlier Atuin version aren't
    /// migrated yet.
    async fn refuse_pending_legacy_data(&self) -> Result<(), SyncError> {
        if self.store.has_any_legacy_payloads().await.map_err(SyncError::local)? {
            return Err(SyncError::LegacyDataPending);
        }
        Ok(())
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
        // The first record that the remote doesn't have.
        let first_missing_remote = remote.map_or(0, |n| n + 1);
        let expected = (local + 1).saturating_sub(first_missing_remote);

        let pb = tag::progress_bar(expected);

        userio::log::info!(
            "sync-upload-start",
            count = expected,
            host = series.host_id.0.as_simple().to_string(),
            tag = series.tag.to_string()
        );

        let range = first_missing_remote..=local;
        let uploaded = match &series.tag {
            #[cfg(feature = "ai")]
            RecordTag::AiSession => {
                let threads = Threads::for_upload(&self.session.store);
                self.upload_tag(&threads, series, range, page_size, &pb).await?
            }
            #[cfg(not(feature = "ai"))]
            RecordTag::AiSession => {
                warn!(
                    host = %series.host_id.0,
                    "skipping ai-session upload because this build lacks the `ai` feature"
                );
                pb.finish_with_message("Skipped ai-session records");
                return Ok(0);
            }
            RecordTag::Kv
            | RecordTag::Script
            | RecordTag::ConfigShellAlias
            | RecordTag::DotfilesVar => {
                self.upload_tag(&SmallTags, series, range, page_size, &pb).await?
            }
            RecordTag::History => {
                self.upload_tag(&LooseHistory, series, range, page_size, &pb).boxed().await?
            }
            RecordTag::Packfile => {
                self.upload_tag(&packfile::Packfiles, series, range, page_size, &pb).boxed().await?
            }
            RecordTag::Other(other) => {
                warn!(
                    host = %series.host_id.0,
                    tag = other.as_str(),
                    "skipping upload for unsupported record tag"
                );
                pb.finish_with_message("Skipped unsupported records");
                return Ok(0);
            }
        };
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
    async fn sync_download_into(
        &self,
        series: &RecordSeriesKey,
        remote: RecordIdx,
        outcome: &mut SyncOutcome,
    ) -> Result<(), SyncError> {
        let page_size = self.session.get_page_size().await;
        let store = &self.session.store;
        // Read the queued retry before planning the download. A retry that another process queues
        // during the download then keeps a newer generation and stays queued.
        let retry = store.queued_retry(series).await.map_err(SyncError::local)?;

        let ranges = self.missing_ranges(series, remote, page_size).await?;
        let expected: u64 = ranges.iter().map(|range| range.end() - range.start() + 1).sum();

        userio::log::info!(
            "sync-download-start",
            count = expected,
            host = series.host_id.0.as_simple().to_string(),
            tag = series.tag.to_string()
        );

        let pb = tag::progress_bar(expected);

        for range in ranges {
            let chunks = (*range.start()..*range.end() + 1).chunks(page_size.get());
            self.download_pages(series, chunks, &pb, outcome).await?;
        }
        if let Some(generation) = retry {
            store.clear_retry_series(series, generation).await.map_err(SyncError::local)?;
        }

        pb.finish_with_message("Downloaded records");

        Ok(())
    }

    /// Plans the index ranges of `series`, up to `remote`, that the local store lacks.
    ///
    /// Each range covers one or more local holes. Holes that are separated by fewer than
    /// `page_size` present records share a range, so that close holes share requests. The present
    /// records in a shared range are downloaded again and ignored.
    async fn missing_ranges(
        &self,
        series: &RecordSeriesKey,
        remote: RecordIdx,
        page_size: NonZeroU64,
    ) -> Result<Vec<RangeInclusive<RecordIdx>>, SyncError> {
        let store = &self.session.store;

        let mut ranges: Vec<RangeInclusive<RecordIdx>> = Vec::new();
        let mut gap = store.first_gap(series, 0).await.map_err(SyncError::local)?;
        while gap <= remote {
            let hole_end =
                match store.next_present_idx(series, gap).await.map_err(SyncError::local)? {
                    Some(present) => (present - 1).min(remote),
                    None => remote,
                };
            match ranges.last_mut() {
                Some(last) if gap - last.end() <= page_size.get() => {
                    *last = *last.start()..=hole_end;
                }
                _ => ranges.push(gap..=hole_end),
            }
            if hole_end == remote {
                break;
            }
            gap = store.first_gap(series, hole_end + 1).await.map_err(SyncError::local)?;
        }

        Ok(ranges)
    }

    #[cfg(test)]
    async fn sync_download(
        &self,
        series: &RecordSeriesKey,
        remote: RecordIdx,
    ) -> Result<SyncOutcome, SyncError> {
        let mut outcome = SyncOutcome::default();
        self.sync_download_into(series, remote, &mut outcome).await?;
        Ok(outcome)
    }

    /// Downloads the record pages that `chunks` covers into the local store, classifying each
    /// record and expanding packfiles along the way.
    #[instrument(level = "trace", skip_all, err)]
    async fn download_pages(
        &self,
        series: &RecordSeriesKey,
        chunks: Chunks<RecordIdx>,
        pb: &ProgressBar,
        outcome: &mut SyncOutcome,
    ) -> Result<(), SyncError> {
        match &series.tag {
            #[cfg(feature = "ai")]
            RecordTag::AiSession => {
                let threads = Threads::for_download(&self.session.store)?;
                self.download_tag(&threads, series, chunks, pb, outcome).await
            }
            RecordTag::Kv
            | RecordTag::Script
            | RecordTag::ConfigShellAlias
            | RecordTag::DotfilesVar => {
                self.download_tag(&SmallTags, series, chunks, pb, outcome).await
            }
            RecordTag::History => {
                self.download_tag(&LooseHistory, series, chunks, pb, outcome).boxed().await
            }
            RecordTag::Packfile => {
                self.download_tag(&packfile::Packfiles, series, chunks, pb, outcome).boxed().await
            }
            #[cfg(not(feature = "ai"))]
            RecordTag::AiSession | RecordTag::Other(_) => {
                self.download_tag(&tag::Unsupported, series, chunks, pb, outcome).await
            }
            #[cfg(feature = "ai")]
            RecordTag::Other(_) => {
                self.download_tag(&tag::Unsupported, series, chunks, pb, outcome).await
            }
        }
    }

    #[instrument(level = "trace", skip_all, err)]
    async fn run_operations(
        &self,
        operations: impl IntoIterator<Item = Operation>,
        packfiles: PackfileMode,
        outcome: &mut SyncOutcome,
    ) -> Result<(), SyncError> {
        for op in operations {
            match op {
                Operation::Upload {
                    series,
                    local,
                    remote,
                } => {
                    if series.tag == RecordTag::Packfile && packfiles == PackfileMode::Disabled {
                        debug!(
                            "server does not advertise PackfileCap; skipping packfile {} upload \
                             op, loose history covers it",
                            series.tag
                        );
                        continue;
                    }
                    outcome.uploaded += self.sync_upload(&series, local, remote).await?;
                }

                Operation::Download { series, remote } => {
                    if series.tag == RecordTag::Packfile && packfiles == PackfileMode::Disabled {
                        debug!(
                            "server does not advertise PackfileCap; skipping packfile {} download \
                             op, loose history covers it",
                            series.tag
                        );
                        continue;
                    }
                    Box::pin(self.sync_download_into(&series, remote, outcome)).await?;
                }

                Operation::Noop { .. } => {}
            }
        }

        Ok(())
    }

    /// Runs `operations` against the remote server and accumulates every committed transfer into
    /// `outcome`.
    ///
    /// When an operation fails partway through, `outcome` retains every page that committed before
    /// the error.
    #[instrument(level = "trace", skip_all, err)]
    async fn sync_remote_into(
        &self,
        operations: impl IntoIterator<Item = Operation>,
        outcome: &mut SyncOutcome,
    ) -> Result<(), SyncError> {
        let packfiles = self.packfile_mode().await;
        self.run_operations(operations, packfiles, outcome).await
    }

    #[cfg(test)]
    #[instrument(level = "trace", skip_all, err)]
    async fn sync_remote(
        &self,
        operations: Vec<Operation>,
    ) -> Result<(u64, Vec<RecordId>), SyncError> {
        let mut outcome = SyncOutcome::default();
        self.sync_remote_into(operations, &mut outcome).await?;
        Ok((outcome.uploaded, outcome.downloaded))
    }

    /// Runs a sync according to the session's [`SyncMode`], recording every committed transfer
    /// into `outcome`.
    ///
    /// If the mode uploads and records of an earlier Atuin version aren't migrated yet, sync
    /// returns [`SyncError::LegacyDataPending`] before it writes anything or contacts the server.
    ///
    /// If the mode downloads, sync first retries the `unknown_version` rows that this build can
    /// decode, so that the download fetches their records again. Sync downloads remote records
    /// next, if the mode downloads. Then sync checks the key as
    /// [`Self::key_valid_against`] describes and returns [`SyncError::WrongKey`] if the check
    /// fails, in every mode. Once the check passes, sync uploads local changes, if the mode
    /// uploads. When a later download page or upload fails, `outcome` retains every download page
    /// that committed before the error.
    // Callers log the error at the level that suits it. For example, the daemon logs a refusal for
    // pending legacy data as a warning.
    #[instrument(level = "trace", skip_all, err(level = "debug"))]
    pub async fn sync_into(&self, outcome: &mut SyncOutcome) -> Result<(), SyncError> {
        if self.session.mode == SyncMode::Off {
            return Err(SyncError::Disabled);
        }
        if self.session.mode.uploads() {
            self.session.refuse_pending_legacy_data().await?;
        }

        self.note_key().await?;
        if self.session.mode.downloads() {
            self.retry_decodable_unknown_versions().await?;
        }

        let (diff, remote_index) = self.session.diff().await?;
        let retry_series = if self.session.mode.downloads() {
            self.session.store.retry_series().await.map_err(SyncError::local)?
        } else {
            Vec::new()
        };
        let mut operations =
            SyncSession::operations_with_retries(diff, &remote_index, retry_series)?;
        match self.session.mode {
            SyncMode::Full => {}
            SyncMode::Upload => operations.retain(|op| !matches!(op, Operation::Download { .. })),
            SyncMode::Download => operations.retain(|op| !matches!(op, Operation::Upload { .. })),
            SyncMode::Off => unreachable!("checked above"),
        }
        let packfiles = self.packfile_mode().await;

        // `SyncSession::operations_with_retries` orders `Noop` and `Download` before `Upload`.
        let upload_start = operations.partition_point(|op| !matches!(op, Operation::Upload { .. }));
        self.run_operations(operations.drain(..upload_start), packfiles, outcome).await?;
        debug_assert!(operations.iter().all(|op| matches!(op, Operation::Upload { .. })));

        self.verify_key(&remote_index).await?;

        if self.session.mode.downloads() {
            let skipped = self
                .session
                .store
                .wrong_key_count_in(&remote_index)
                .await
                .map_err(SyncError::local)?;
            if skipped > 0 {
                userio::log::warn!("sync-records-skipped-wrong-key", count = skipped);
            }
        }

        self.run_operations(operations, packfiles, outcome).await
    }

    /// Runs a sync according to the session's [`SyncMode`], returning transfer counts and the
    /// history commands whose live rows changed.
    #[cfg(test)]
    #[instrument(level = "trace", skip_all, err)]
    async fn sync_with_outcome(&self) -> Result<SyncOutcome, SyncError> {
        let mut outcome = SyncOutcome::default();
        self.sync_into(&mut outcome).await?;
        Ok(outcome)
    }

    /// Runs a sync according to the session's [`SyncMode`].
    ///
    /// Returns the number of uploaded records and the identifiers of downloaded records.
    #[cfg(test)]
    async fn sync(&self) -> Result<(u64, Vec<RecordId>), SyncError> {
        let outcome = self.sync_with_outcome().await?;
        Ok((outcome.uploaded, outcome.downloaded))
    }

    /// Checks the key, then downloads `scope` into the store. Records every committed page in
    /// `outcome`.
    ///
    /// The key check is the one that [`Self::key_valid_against`] describes, and it runs before
    /// the pull changes anything. [`PullScope::ReplaceLocal`] refuses with [`PullError::Refused`]
    /// if deleting the local records could lose a record that only this machine holds. The pull
    /// runs in every [`SyncMode`].
    // Callers report the error. For example, `atuin store pull` prints a refusal for the user.
    #[instrument(level = "trace", skip_all, err(level = "debug"))]
    pub async fn pull(&self, scope: PullScope, outcome: &mut SyncOutcome) -> Result<(), PullError> {
        let store = &self.session.store;
        let remote_index = self.session.record_status().await?;
        // A forced pull under the wrong key would turn every local record into a skipped row, so
        // the key check runs before anything changes.
        self.verify_key(&remote_index).await?;

        let tag = match scope {
            PullScope::Missing { tag } => tag,
            PullScope::ReplaceLocal { host_id } => {
                let local_index = store.status().await.map_err(SyncError::local)?;
                scope::check_force_pull(&local_index, &remote_index, host_id, self.session.mode)
                    .map_err(PullError::Refused)?;

                userio::log::info!("store-pull-force");
                userio::log::info!("store-pull-clear");
                store.delete_all().await.map_err(SyncError::local)?;
                // Clearing the store removed all of live history.
                outcome.history_changes = LiveHistoryChanges::TooMany;
                None
            }
        };

        self.note_key().await?;
        self.retry_decodable_unknown_versions().await?;

        let local_index = store.status().await.map_err(SyncError::local)?;
        let diff = local_index.diff(&remote_index);
        let retry_series = store.retry_series().await.map_err(SyncError::local)?;
        let downloads = SyncSession::operations_with_retries(diff, &remote_index, retry_series)?
            .into_iter()
            .filter(|op| match op {
                Operation::Download { series, .. } => {
                    tag.as_ref().is_none_or(|tag| *tag == series.tag)
                }
                Operation::Upload { .. } | Operation::Noop { .. } => false,
            });
        self.sync_remote_into(downloads, outcome).await?;
        Ok(())
    }

    /// Uploads `scope` and returns the number of uploaded records.
    ///
    /// If records of an earlier Atuin version aren't migrated yet, the push refuses with
    /// [`SyncError::LegacyDataPending`] before it changes anything on the server.
    /// [`PushScope::ReplaceRemote`] also counts the thread records that a build without the `ai`
    /// feature leaves pending, because deleting the remote store would lose its copy of them.
    /// [`PushScope::Series`] checks the key as [`Self::key_valid_against`] describes.
    /// [`PushScope::ReplaceRemote`] skips the key check. If the local store holds skipped rows,
    /// [`PushScope::ReplaceRemote`] refuses with [`PushError::SkippedRecords`], because the push
    /// can't upload the records of those rows again. The push runs in every [`SyncMode`].
    // Callers report the error. For example, `atuin store push` prints a refusal for the user.
    #[instrument(level = "trace", skip_all, err(level = "debug"))]
    pub async fn push(&self, scope: PushScope) -> Result<u64, PushError> {
        match scope {
            PushScope::Series { host, tag } => {
                self.session.refuse_pending_legacy_data().await?;
                let (diff, remote_index) = self.session.diff().await?;
                self.verify_key(&remote_index).await?;
                Ok(self
                    .upload_diff(diff, |series| {
                        series.host_id == host && tag.as_ref().is_none_or(|tag| *tag == series.tag)
                    })
                    .await?)
            }
            PushScope::ReplaceRemote => {
                let store = &self.session.store;
                if store.has_legacy_payloads_for_any_build().await.map_err(SyncError::local)? {
                    return Err(SyncError::LegacyDataPending.into());
                }
                let skipped = store.skipped_counts().await.map_err(SyncError::local)?;
                if !skipped.is_empty() {
                    return Err(PushError::SkippedRecords(skipped));
                }

                userio::log::info!("store-push-force");
                userio::log::info!("store-push-clear");
                self.session.client.delete_store().await.map_err(SyncError::remote)?;

                let (diff, _) = self.session.diff().await?;
                Ok(self.upload_diff(diff, |_| true).await?)
            }
        }
    }

    /// Uploads the series of `diff` that this store holds past the remote and that `include`
    /// accepts. Returns the number of uploaded records.
    async fn upload_diff(
        &self,
        diff: Vec<Diff>,
        include: impl Fn(&RecordSeriesKey) -> bool,
    ) -> Result<u64, SyncError> {
        let uploads = SyncSession::operations(diff)?.into_iter().filter(|op| match op {
            Operation::Upload { series, .. } => include(series),
            Operation::Download { .. } | Operation::Noop { .. } => false,
        });
        let mut outcome = SyncOutcome::default();
        self.sync_remote_into(uploads, &mut outcome).await?;
        Ok(outcome.uploaded)
    }

    /// Notes the key in the store, which deletes the `wrong_key` rows if the key changed.
    async fn note_key(&self) -> Result<(), SyncError> {
        let cleared = self
            .session
            .store
            .note_key_and_clear_wrong_key(&self.key.key_id())
            .await
            .map_err(SyncError::local)?;
        if cleared > 0 {
            debug!(cleared, "cleared wrong_key rows after key change");
        }
        Ok(())
    }

    /// Deletes the `unknown_version` rows that this build can decode, so that the next download
    /// fetches their records again.
    async fn retry_decodable_unknown_versions(&self) -> Result<(), SyncError> {
        let retried = self
            .session
            .store
            .retry_unknown_versions_if_decoder_changed()
            .await
            .map_err(SyncError::local)?;
        if retried > 0 {
            debug!(retried, "retrying unknown_version rows that this build can decode");
        }
        Ok(())
    }
}
