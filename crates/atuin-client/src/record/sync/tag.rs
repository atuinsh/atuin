//! The upload and download loops that every record tag shares, and the steps that each tag plugs
//! into them.

use std::future::Future;
use std::ops::RangeInclusive;

use atuin_common::encryption::paseto_v4;
use atuin_common::range::Chunks;
use atuin_domain::record::{EncryptedData, Record, RecordIdx, RecordSeriesKey};
use easy_cast::Conv;
use eyre::Result;
use futures::StreamExt;
use indicatif::{ProgressBar, ProgressState, ProgressStyle};

use super::{Keyed, SyncError, SyncOutcome, TagContext};
use crate::record::classify::{DecryptionKey, SkippedRecord, classify_unsupported_record};
use crate::record::decode::map_parallel;

/// Returns a progress bar for a transfer of `len` records.
pub(super) fn progress_bar(len: u64) -> ProgressBar {
    let pb = ProgressBar::new(len);
    pb.set_style(
        ProgressStyle::with_template(
            "{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {human_pos}/{human_len} \
             ({eta})",
        )
        .unwrap()
        .with_key("eta", |state: &ProgressState, w: &mut dyn std::fmt::Write| {
            write!(w, "{:.1}s", state.eta().as_secs_f64()).unwrap();
        })
        .progress_chars("#>-"),
    );
    pb
}

/// The steps that upload the stored records of one tag.
pub trait TagUpload: Sync {
    /// A stored record of this tag.
    type Stored: Send + 'static;

    /// Loads up to `limit` stored records of `series` whose index falls within `range`, ordered
    /// by ascending index.
    fn page(
        &self,
        ctx: &TagContext<'_>,
        series: &RecordSeriesKey,
        range: RangeInclusive<RecordIdx>,
        limit: u64,
    ) -> impl Future<Output = Result<Vec<Self::Stored>, SyncError>> + Send;

    /// Returns the index of `stored` within its series.
    fn idx(stored: &Self::Stored) -> RecordIdx;

    /// Builds the wire records that upload `page`.
    ///
    /// The returned records omit the stored records that have nothing to upload. Anything that the
    /// server needs before the wire records is uploaded before this returns.
    fn prepare_upload(
        &self,
        ctx: &TagContext<'_>,
        page: Vec<Self::Stored>,
    ) -> impl Future<Output = Result<Vec<Record<EncryptedData>>, SyncError>> + Send;
}

/// Encrypts `page` across worker threads with `encrypt`, which returns `None` for a stored record
/// that has nothing to upload.
pub async fn encrypt_in_parallel<S: Send + 'static>(
    ctx: &TagContext<'_>,
    page: Vec<S>,
    encrypt: fn(S, &paseto_v4::Key) -> Result<Option<Record<EncryptedData>>>,
) -> Result<Vec<Record<EncryptedData>>, SyncError> {
    let key = ctx.key().clone();
    map_parallel(page, move |stored| encrypt(stored, &key))
        .await
        .into_iter()
        .filter_map(Result::transpose)
        .collect::<Result<Vec<_>>>()
        .map_err(|e| {
            error!("failed to encode upload page: {e:?}");
            SyncError::local(e)
        })
}

/// The steps that download the remote records of one tag.
pub trait TagDownload: Sync {
    /// A downloaded record of this tag, classified and ready to store.
    type Entry: Send + 'static;

    /// Classifies each record of `page`, fetching whatever the records need.
    fn decode_page(
        &self,
        ctx: &TagContext<'_>,
        page: Vec<Record<EncryptedData>>,
        outcome: &mut SyncOutcome,
    ) -> impl Future<Output = Result<Vec<Self::Entry>, SyncError>> + Send;

    /// Stores `entries` and adds the stored records to `outcome`.
    fn apply(
        &self,
        ctx: &TagContext<'_>,
        entries: Vec<Self::Entry>,
        outcome: &mut SyncOutcome,
    ) -> impl Future<Output = Result<(), SyncError>> + Send;
}

/// Classifies `page` across worker threads with `decode`.
pub async fn decode_in_parallel<E: Send + 'static>(
    ctx: &TagContext<'_>,
    page: Vec<Record<EncryptedData>>,
    decode: fn(Record<EncryptedData>, &DecryptionKey) -> E,
) -> Vec<E> {
    let key = DecryptionKey::new(ctx.key().clone());
    map_parallel(page, move |record| decode(record, &key)).await
}

impl Keyed<'_> {
    /// Uploads the stored records of `series` within `range` through `tag`, in pages of
    /// `page_size` records.
    ///
    /// Returns the number of uploaded records.
    pub(super) async fn upload_tag<T: TagUpload>(
        &self,
        tag: &T,
        series: &RecordSeriesKey,
        range: RangeInclusive<RecordIdx>,
        page_size: u64,
        pb: &ProgressBar,
    ) -> Result<u64, SyncError> {
        if range.is_empty() {
            return Ok(0);
        }

        let ctx = TagContext { keyed: self };

        let first_idx = *range.start();
        let last_local = *range.end();
        let mut next_idx = first_idx;
        let mut uploaded = 0u64;

        while next_idx <= last_local {
            let page = tag.page(&ctx, series, next_idx..=last_local, page_size).await?;
            let Some(last_idx) = page.last().map(T::idx) else {
                break;
            };
            next_idx = last_idx + 1;

            let to_post = tag.prepare_upload(&ctx, page).await?;
            if !to_post.is_empty() {
                self.session.client.post_records(&to_post).await.map_err(|e| {
                    error!("failed to post records: {e:?}");
                    SyncError::remote(e)
                })?;
                uploaded += u64::conv(to_post.len());
            }

            pb.set_position(next_idx - first_idx);
        }

        Ok(uploaded)
    }

    /// Downloads the remote records of `series` that `chunks` covers through `tag`.
    pub(super) async fn download_tag<T: TagDownload>(
        &self,
        tag: &T,
        series: &RecordSeriesKey,
        chunks: Chunks<RecordIdx>,
        pb: &ProgressBar,
        outcome: &mut SyncOutcome,
    ) -> Result<(), SyncError> {
        let ctx = TagContext { keyed: self };
        let mut progress = 0u64;

        let pages = self.session.client.records(series).stream(chunks);
        futures::pin_mut!(pages);
        while let Some(page) = pages.next().await {
            let page = page.map_err(SyncError::remote)?;
            let page_len = u64::conv(page.len());

            let entries = tag.decode_page(&ctx, page, outcome).await?;
            tag.apply(&ctx, entries, outcome).await?;

            progress += page_len;
            pb.set_position(progress);
        }

        Ok(())
    }
}

/// Records of tags that this build doesn't decode, which download as skipped log rows.
pub(super) struct Unsupported;

impl TagDownload for Unsupported {
    type Entry = SkippedRecord;

    async fn decode_page(
        &self,
        ctx: &TagContext<'_>,
        page: Vec<Record<EncryptedData>>,
        _outcome: &mut SyncOutcome,
    ) -> Result<Vec<Self::Entry>, SyncError> {
        Ok(decode_in_parallel(ctx, page, classify_unsupported_record).await)
    }

    async fn apply(
        &self,
        ctx: &TagContext<'_>,
        entries: Vec<Self::Entry>,
        _outcome: &mut SyncOutcome,
    ) -> Result<(), SyncError> {
        ctx.store().push_skipped(&entries).await.map_err(SyncError::local)
    }
}
