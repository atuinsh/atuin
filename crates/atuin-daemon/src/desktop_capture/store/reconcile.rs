//! Passes over the stored contents, for the reconciler to rebuild the search index from.
//!
//! A batch of a pass first lists the contents that it meets for the first time. The reconciler
//! asks the search index which of them the index lacks, and the pass then expands only those.

use std::collections::{HashMap, HashSet};

use atuin_desktop_capture::ContentHash;
use atuin_desktop_capture::encoding::decode;
use tracing::warn;
use uuid::Uuid;

use super::keyspaces::Reader;
use super::model::{ContentKey, IndexItem, SegmentInfo, SegmentKey, StoreError};
use super::schema::BodyKind;
use super::tree::{self, Expanded};

/// One pass of the reconciler over the records after a watermark.
///
/// A pass keeps the last tree that it expanded in each open segment, so that it decodes each
/// delta chain about once.
#[derive(Debug, Default)]
pub struct Pass {
    /// The last record that the pass has read.
    through: Option<Uuid>,
    /// The segments that the pass met and has not seen end yet.
    segments: HashMap<SegmentKey, SegmentPass>,
    /// The segments whose end the last batch read, which the pass forgets when the next batch
    /// starts.
    ended: Vec<SegmentKey>,
    /// Shared scratch buffer reused across delta-chain expansions in this pass.
    spare: Vec<u8>,
}

/// Lazily loaded metadata of a segment's start record.
#[derive(Debug, Default)]
enum SegmentInfoState {
    /// Not loaded yet; only loaded if the reconciler actually needs to expand a missing content.
    #[default]
    Unloaded,
    Loaded(SegmentInfo),
    /// The segment's start is missing or damaged, so the pass skips the segment's contents.
    Skipped,
}

/// What a pass knows of one segment.
#[derive(Debug, Default)]
struct SegmentPass {
    info: SegmentInfoState,
    /// The contents of the segment that the pass has handed out.
    done: HashSet<ContentHash>,
    last: Option<Expanded>,
}

/// One batch of a reconciliation pass, from
/// [`DesktopStore::reconcile_batch`](super::DesktopStore::reconcile_batch).
#[derive(Debug)]
pub struct Batch {
    candidates: Vec<ContentKey>,
    through: Option<Uuid>,
    pass: Pass,
}

impl Batch {
    /// The contents that the batch met for the first time in its pass, in the order of their
    /// first observation.
    #[must_use]
    pub fn candidates(&self) -> &[ContentKey] {
        &self.candidates
    }

    /// The last record that the batch read. `None` when the batch didn't find any record.
    #[must_use]
    pub const fn through(&self) -> Option<Uuid> {
        self.through
    }

    /// Advances the pass past this batch without expanding any of its candidates.
    #[must_use]
    pub fn skip(self) -> Pass {
        self.pass
    }

    /// Expands `wanted`, which are candidates of this batch, and returns the items together with
    /// the continuing pass.
    pub(super) fn expand(
        mut self,
        reader: &Reader<'_>,
        wanted: impl IntoIterator<Item = ContentKey>,
    ) -> Result<Expansion, StoreError> {
        let items = self.pass.expand(reader, wanted)?;
        Ok(Expansion {
            items,
            pass: self.pass,
        })
    }
}

/// The contents that a pass expanded, from
/// [`DesktopStore::expand_batch`](super::DesktopStore::expand_batch).
#[derive(Debug)]
pub struct Expansion {
    /// The items of the search index for the contents, in order.
    pub items: Vec<IndexItem>,
    /// The pass, which continues after its last batch.
    pub pass: Pass,
}

impl Pass {
    /// A pass over the records after the record `through`, or over every record.
    #[must_use]
    pub fn after(through: Option<Uuid>) -> Self {
        Self {
            through,
            ..Self::default()
        }
    }

    /// The next batch of the pass: the contents of the `Observed` records among the next
    /// `limit` records after the watermark, each content once per pass.
    ///
    /// The batch leaves every content unexpanded and defers loading segment starts until
    /// [`Self::expand`] actually needs them. A record with a damaged key or body is logged and
    /// skipped.
    pub(super) fn next_batch(
        mut self,
        reader: &Reader<'_>,
        limit: usize,
    ) -> Result<Batch, StoreError> {
        for segment in self.ended.drain(..) {
            self.segments.remove(&segment);
        }
        let mut candidates = Vec::new();
        let mut through = None;
        for raw in reader.intact_key_records_after(self.through).take(limit) {
            let raw = raw?;
            through = Some(raw.id);
            let id = raw.id;
            let observed = raw.head().map(|head| match head.body {
                BodyKind::Observed(observed) => Some(ContentKey {
                    segment: head.segment,
                    hash: observed.hash,
                }),
                // An ended segment doesn't gain any more contents, so the pass can drop the
                // segment's last tree.
                BodyKind::SegmentEnded => {
                    self.ended.push(head.segment);
                    None
                }
                BodyKind::SegmentStarted(_) => None,
            });
            let ContentKey { segment, hash } = match observed {
                Ok(Some(key)) => key,
                Ok(None) => continue,
                Err(err) if err.is_damage() => {
                    warn!(%err, record = %id, "skipped a damaged desktop capture record");
                    continue;
                }
                Err(err) => return Err(err),
            };
            if self.segments.entry(segment).or_default().done.insert(hash) {
                candidates.push(ContentKey { segment, hash });
            }
        }
        self.through = through.or(self.through);
        Ok(Batch {
            candidates,
            through,
            pass: self,
        })
    }

    /// The items of the search index for `wanted`, which are candidates of the pass's last
    /// batch, in order.
    ///
    /// A content whose segment start or stored tree is damaged is logged and left out.
    fn expand(
        &mut self,
        reader: &Reader<'_>,
        wanted: impl IntoIterator<Item = ContentKey>,
    ) -> Result<Vec<IndexItem>, StoreError> {
        let mut items = Vec::new();
        for key in wanted {
            let known = self.segments.entry(key.segment).or_default();
            if let Some(item) = known.expand(reader, key, &mut self.spare)? {
                items.push(item);
            }
        }
        Ok(items)
    }
}

impl SegmentPass {
    /// Expands `key` using lazily loaded segment metadata and a shared scratch buffer.
    fn expand(
        &mut self,
        reader: &Reader<'_>,
        key: ContentKey,
        spare: &mut Vec<u8>,
    ) -> Result<Option<IndexItem>, StoreError> {
        if matches!(self.info, SegmentInfoState::Unloaded) {
            self.info = match reader.started(key.segment) {
                Ok(Some(started)) => SegmentInfoState::Loaded(started.into_info()),
                Ok(None) => {
                    warn!(segment = %key.segment, "a desktop capture segment doesn't have a start");
                    SegmentInfoState::Skipped
                }
                Err(err) if err.is_damage() => {
                    warn!(%err, segment = %key.segment, "a desktop capture segment's start is damaged");
                    SegmentInfoState::Skipped
                }
                Err(err) => return Err(err),
            };
        }
        let SegmentInfoState::Loaded(info) = &self.info else {
            return Ok(None);
        };
        match tree::expand_into(reader, key, &mut self.last, spare)
            .and_then(|tree| Ok(IndexItem::text_of(&decode(tree)?)))
        {
            Ok(text) => Ok(Some(info.item(key, text))),
            Err(err) if err.is_damage() => {
                warn!(%err, segment = %key.segment, "skipped a desktop capture content whose stored tree is damaged");
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }
}
