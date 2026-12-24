//! The read side: segments, their snapshots, and search hits.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::time::SystemTime;

use atuin_common::string::excerpt_around;
use atuin_desktop_capture::encoding::decode;
use atuin_desktop_capture::{Completeness, ContentHash, Node, Trigger, render, render_plain};
use tracing::warn;
use uuid::Uuid;

use super::keyspaces::{Headed, Keyspaces, Reader, Started};
use super::model::{
    AppTally, AppTotals, ContentKey, DialogText, IndexItem, Kinds, Matched, MatchedContent,
    MatchedRecord, RecentActivity, RecordText, RecordTexts, SegmentFilter, SegmentKey, SegmentKind,
    SegmentSnapshots, SegmentSummary, SnapshotSummary, SnapshotText, Span, StoreError, Tally,
    TextBudget, Which,
};
use super::open::{OpenSegments, OpenSnapshot};
use super::schema::{self, BodyKind, SegmentStart, StoredBody, Timestamp};
use super::tree::{self, Expanded};

/// The segment kinds returned by [`View::recent_activity`].
const RECENT_ACTIVITY_KINDS: Kinds =
    Kinds::from_slice(&[SegmentKind::Active, SegmentKind::Dialog, SegmentKind::Notification]);

/// A snapshot of the keyspaces together with the segments that were open when the snapshot was
/// taken.
///
/// A segment that ends after the snapshot was taken reads as open. See [`super::open`] for why
/// the snapshot and the open segments agree.
pub struct View<'a> {
    reader: Reader<'a>,
    open: BTreeSet<SegmentKey>,
}

/// `result`, or `Ok(None)` in place of an error from damage, which the read logs.
fn skip_damage<T>(
    result: Result<Option<T>, StoreError>,
    segment: SegmentKey,
) -> Result<Option<T>, StoreError> {
    match result {
        Err(err) if err.is_damage() => {
            warn!(%err, %segment, "skipped a damaged desktop capture segment");
            Ok(None)
        }
        result => result,
    }
}

/// An `Observed` record of a segment.
struct Seen {
    id: Uuid,
    at: SystemTime,
    hash: ContentHash,
    trigger: Option<Trigger>,
    nodes: u64,
}

impl Seen {
    /// The observation that a record makes, when it is an `Observed` record.
    fn of(headed: &Headed) -> Option<Self> {
        match headed.head.body {
            BodyKind::Observed(observed) => Some(Self {
                id: headed.id,
                at: headed.head.at.into(),
                hash: observed.hash,
                trigger: observed.trigger,
                nodes: observed.nodes,
            }),
            BodyKind::SegmentStarted(_) | BodyKind::SegmentEnded => None,
        }
    }
}

/// A snapshot targeted by [`read_snapshots`].
struct SnapshotTarget {
    id: Uuid,
    hash: ContentHash,
}

/// A snapshot that a read chose, with its segment.
struct Chosen {
    segment: SegmentSummary,
    seen: Seen,
}

/// Per-segment state accumulated directly during a single linear pass over `records`.
struct SegmentAccum {
    started: Started,
    ended: Option<SystemTime>,
    last_at: Timestamp,
    snapshots: u32,
    latest_seen: Option<Seen>,
}

/// A summarized segment together with its latest observation, produced from [`SegmentAccum`].
struct Summarized {
    summary: SegmentSummary,
    latest_seen: Option<Seen>,
}

impl SegmentAccum {
    const fn new(started: Started) -> Self {
        let last_at = started.at;
        Self {
            started,
            ended: None,
            last_at,
            snapshots: 0,
            latest_seen: None,
        }
    }

    /// Converts this accumulated segment into its summary, ending non-open segments without an
    /// explicit end record at their last intact record.
    fn finish(self, key: SegmentKey, open: &BTreeSet<SegmentKey>) -> Summarized {
        let ended = self.ended.or_else(|| (!open.contains(&key)).then(|| self.last_at.into()));
        let SegmentStart {
            kind,
            app,
            title,
            url,
        } = self.started.start;
        Summarized {
            summary: SegmentSummary {
                key,
                kind,
                app,
                title,
                url,
                started: self.started.at.into(),
                ended,
                snapshots: self.snapshots,
            },
            latest_seen: self.latest_seen,
        }
    }
}

/// What a single-pass range scan knows about a candidate segment.
enum ScannedSegment {
    /// The segment's start record appeared in the scan and passed the filter, so every intact
    /// record of the segment was accumulated in the same pass.
    Complete(SegmentAccum),
    /// The segment's start record appeared in the scan and failed the filter.
    Rejected,
    /// The segment started before the scan boundary, is open without a record in the scan, or had
    /// a missing/damaged start record, so it needs a lookup.
    NeedsLookup,
}

/// The output of a single linear pass over `records` starting at `filter.from`.
#[derive(Default)]
struct RangeScan {
    segments: BTreeMap<SegmentKey, ScannedSegment>,
    /// Records whose bodies failed to decode during the scan.
    damaged: BTreeSet<Uuid>,
}

/// What a deletion by a filter removes, from [`View::selected_by`].
#[derive(Debug, Default)]
pub struct Selected {
    /// The segments that the filter selects, oldest first.
    pub segments: Vec<SegmentKey>,
    /// The damaged records in the filter's time range that no segment lists.
    pub orphans: Vec<Uuid>,
    /// The damaged segments and records that the filter can select, but whose damage hides
    /// whether the filter selects them. A segment appears as its key.
    pub undecided: Vec<Uuid>,
}

/// One segment chosen by the shared selection pass used by [`View::tally`] and
/// [`View::selected_by`].
enum SelectedSegment {
    Complete {
        key: SegmentKey,
        acc: SegmentAccum,
    },
    NeedsSummary {
        key: SegmentKey,
        started: Started,
    },
    DamagedStart(SegmentKey),
}

impl SelectedSegment {
    const fn key(&self) -> SegmentKey {
        match *self {
            Self::Complete { key, .. }
            | Self::NeedsSummary { key, .. }
            | Self::DamagedStart(key) => key,
        }
    }
}

/// Shared selection result powering both [`View::tally`] and [`View::selected_by`].
#[derive(Default)]
struct FilterSelection {
    segments: Vec<SelectedSegment>,
    orphans: Vec<Uuid>,
    undecided: Vec<Uuid>,
}

/// What the start of a segment is, from [`View::start_of`].
enum Start {
    Intact(Started),
    /// The view doesn't hold any record of the segment, because the segment started after the
    /// view's snapshot was taken.
    Later,
    /// The start is missing or damaged, though the view holds other records of the segment.
    Damaged,
}

/// The totals of a tally, which [`View::tally`] adds segments to.
#[derive(Default)]
struct Totals {
    apps: BTreeMap<String, AppTotals>,
    span: Option<Span>,
}

impl Totals {
    /// Adds a segment that ends at `ended`, or at `to` when the segment is open.
    fn add(&mut self, summary: SegmentSummary, to: SystemTime) {
        let ended = summary.ended.unwrap_or(to);
        self.span = Some(match self.span {
            None => Span {
                from: summary.started,
                to: ended,
            },
            Some(span) => Span {
                from: span.from.min(summary.started),
                to: span.to.max(ended),
            },
        });
        let totals = self.apps.entry(summary.app).or_default();
        if summary.kind == SegmentKind::Notification {
            totals.notifications += 1;
        } else {
            totals.windows += 1;
            totals.snapshots += u64::from(summary.snapshots);
            totals.duration += ended.duration_since(summary.started).unwrap_or_default();
        }
    }

    fn into_tally(self, damaged: usize) -> Tally {
        Tally {
            apps: self.apps.into_iter().map(|(app, totals)| AppTally { app, totals }).collect(),
            span: self.span,
            damaged: u64::try_from(damaged).unwrap_or(u64::MAX),
        }
    }
}

/// The key of the segment that the record `id` belongs to. `None` when the store doesn't hold
/// the record or its segment.
pub fn segment_of(reader: &Reader<'_>, id: Uuid) -> Result<Option<SegmentKey>, StoreError> {
    let Some(raw) = reader.raw_record(id)? else {
        return Ok(None);
    };
    let segment = raw.head()?.segment;
    Ok(reader.has_segment(segment)?.then_some(segment))
}

/// The segment of the snapshot `record`. `None` when `record` isn't a snapshot.
fn snapshot_segment(reader: &Reader<'_>, record: Uuid) -> Result<Option<SegmentKey>, StoreError> {
    let Some(raw) = reader.raw_record(record)? else {
        return Ok(None);
    };
    let head = raw.head()?;
    Ok(matches!(head.body, BodyKind::Observed(_)).then_some(head.segment))
}

/// The segment that `id` names: the segment of the snapshot `id`, or else the segment whose key
/// is `id`, which may not exist.
fn named_segment(reader: &Reader<'_>, id: Uuid) -> Result<SegmentKey, StoreError> {
    Ok(snapshot_segment(reader, id)?.unwrap_or(SegmentKey(id)))
}

/// Reads the snapshots `records` of the segment that `id` names, as texts within `budget`, in the
/// order of the segment's snapshots.
///
/// `id` names the segment or one of its snapshots. Damaged records and records other than
/// snapshots of the segment are left out, and [`RecordTexts::damaged`] counts the damaged ones.
/// Returns `None` when the segment is unknown.
pub fn read_snapshots(
    reader: &Reader<'_>,
    id: Uuid,
    records: &HashSet<Uuid>,
    budget: TextBudget,
) -> Result<Option<RecordTexts>, StoreError> {
    let segment = named_segment(reader, id)?;
    if reader.started(segment)?.is_none() {
        return Ok(None);
    }
    let mut chosen = Vec::with_capacity(records.len());
    let mut damaged = 0_usize;
    for &record_id in records {
        let Some(raw) = reader.raw_record(record_id)? else {
            continue;
        };
        let head = match raw.head() {
            Ok(head) => head,
            Err(err) if err.is_damage() => {
                warn!(
                    %err,
                    %segment,
                    record = %record_id,
                    "skipped a damaged desktop capture record"
                );
                damaged += 1;
                continue;
            }
            Err(err) => return Err(err),
        };
        if head.segment != segment {
            continue;
        }
        if let BodyKind::Observed(observed) = head.body {
            chosen.push(SnapshotTarget {
                id: record_id,
                hash: observed.hash,
            });
        }
    }
    // Record IDs are strictly monotonic in write order, so sorting by ID preserves snapshot order.
    chosen.sort_unstable_by_key(|target| target.id);
    let found = chosen.len();
    // A content is usually a delta of the content before it, so each expansion reuses the last
    // expanded tree and a shared scratch buffer. Consecutive snapshots with identical hashes also
    // reuse the last rendered text without decoding or rendering again.
    let mut last_expanded: Option<Expanded> = None;
    let mut spare = Vec::new();
    let mut texts: Vec<RecordText> = Vec::with_capacity(found);
    let mut total = 0_usize;
    let mut left_out = 0;
    for (position, target) in chosen.into_iter().enumerate() {
        if last_expanded.as_ref().is_some_and(|known| known.hash == target.hash)
            && let Some(prev) = texts.last()
        {
            total = total.saturating_add(prev.text.len());
            if total > budget.total {
                left_out = found - position;
                break;
            }
            let record = RecordText {
                record: target.id,
                text: prev.text.clone(),
                truncated: prev.truncated,
            };
            texts.push(record);
            continue;
        }
        let key = ContentKey {
            segment,
            hash: target.hash,
        };
        let root = tree::expand_into(reader, key, &mut last_expanded, &mut spare)
            .and_then(|tree| decode(tree).map_err(StoreError::from));
        let root = match root {
            Ok(root) => root,
            Err(err) if err.is_damage() => {
                warn!(
                    %err,
                    %segment,
                    record = %target.id,
                    "skipped a desktop capture snapshot whose content is damaged"
                );
                // The next snapshot can't reuse a tree that didn't decode.
                last_expanded = None;
                damaged += 1;
                continue;
            }
            Err(err) => return Err(err),
        };
        let rendered = render(&root, budget.per_text);
        total = total.saturating_add(rendered.text.len());
        if total > budget.total && !texts.is_empty() {
            left_out = found - position;
            break;
        }
        texts.push(RecordText {
            record: target.id,
            text: rendered.text,
            truncated: rendered.completeness == Completeness::Truncated,
        });
    }
    Ok(Some(RecordTexts {
        texts,
        left_out,
        damaged,
    }))
}

/// The content of a search hit that [`View::admit`] found, with its snippet extracted on the
/// blocking pool so the full snapshot text drops immediately.
pub fn matched_content(
    reader: &Reader<'_>,
    key: ContentKey,
    found: MatchedRecord,
    query: &str,
    snippet_chars: usize,
) -> Result<MatchedContent, StoreError> {
    let root = decode(&tree::tree(reader, key)?)?;
    let text = IndexItem::text_of(&root);
    let snippet = excerpt_around(&text, query.split_whitespace(), snippet_chars).to_owned();
    Ok(MatchedContent {
        key,
        kind: found.segment.kind,
        app: found.segment.app,
        title: found.segment.title,
        snippet,
        record: found.record,
        at: found.at,
    })
}

impl<'a> View<'a> {
    pub fn new(keyspaces: &'a Keyspaces, open: &OpenSegments) -> Self {
        let OpenSnapshot { reader, open } = open.snapshot(keyspaces);
        Self { reader, open }
    }

    /// The segment that the record `id` belongs to.
    pub fn lookup(&self, id: Uuid) -> Result<Option<SegmentSummary>, StoreError> {
        let Some(key) = segment_of(&self.reader, id)? else {
            return Ok(None);
        };
        let Some(started) = self.reader.started(key)? else {
            return Ok(None);
        };
        Ok(Some(self.summarize(key, started)?))
    }

    /// The segments that overlap the filter's time range, oldest first.
    ///
    /// A damaged segment is logged and left out.
    pub fn segments(&self, filter: &SegmentFilter) -> Result<Vec<SegmentSummary>, StoreError> {
        if filter.matches_nothing() {
            return Ok(Vec::new());
        }
        let scan = self.scan_range(filter)?;
        let mut results = Vec::new();
        for (key, state) in scan.segments {
            match state {
                ScannedSegment::Rejected => {}
                ScannedSegment::Complete(acc) => {
                    if self.open.contains(&key)
                        || SystemTime::from(acc.started.at) >= filter.from
                        || SystemTime::from(acc.last_at) >= filter.from
                    {
                        results.push(acc.finish(key, &self.open).summary);
                    }
                }
                ScannedSegment::NeedsLookup => {
                    if let Some(started) = skip_damage(self.admitted(key, filter), key)? {
                        results.push(self.summarize(key, started)?);
                    }
                }
            }
        }
        Ok(results)
    }

    /// The segments of the filter's application and kinds that started before the filter's time
    /// range and overlap the range. A damaged segment is logged and left out.
    pub fn straddling(&self, filter: &SegmentFilter) -> Result<Vec<SegmentKey>, StoreError> {
        if filter.matches_nothing() {
            return Ok(Vec::new());
        }
        let mut straddling = Vec::new();
        for (key, state) in self.scan_range(filter)?.segments {
            let started = match state {
                ScannedSegment::Rejected => continue,
                // The scan can meet the start of a segment that started before the range, because
                // a record's id comes from the time of the record's write.
                ScannedSegment::Complete(acc) => {
                    if !self.open.contains(&key) && SystemTime::from(acc.last_at) < filter.from {
                        continue;
                    }
                    acc.started.at
                }
                ScannedSegment::NeedsLookup => {
                    match skip_damage(self.admitted(key, filter), key)? {
                        Some(started) => started.at,
                        None => continue,
                    }
                }
            };
            if SystemTime::from(started) < filter.from {
                straddling.push(key);
            }
        }
        Ok(straddling)
    }

    /// What a deletion by `filter` removes: every segment that [`Self::segments`] lists for
    /// `filter`, and the damaged segments and records that `filter` can select.
    pub fn selected_by(&self, filter: &SegmentFilter) -> Result<Selected, StoreError> {
        let selection = self.select_for_filter(filter)?;
        Ok(Selected {
            segments: selection.segments.into_iter().map(|seg| seg.key()).collect(),
            orphans: selection.orphans,
            undecided: selection.undecided,
        })
    }

    /// The shared selection pass used by both [`Self::tally`] and [`Self::selected_by`].
    fn select_for_filter(&self, filter: &SegmentFilter) -> Result<FilterSelection, StoreError> {
        if filter.matches_nothing() {
            return Ok(FilterSelection::default());
        }
        let RangeScan {
            mut segments,
            damaged,
        } = self.scan_range(filter)?;
        let mut selection = FilterSelection::default();
        let mut segments_with_damage = BTreeSet::new();
        if !damaged.is_empty() {
            let listing = self.reader.segments_listing(&damaged)?;
            for &seg in listing.values() {
                segments_with_damage.insert(seg);
                segments.entry(seg).or_insert(ScannedSegment::NeedsLookup);
            }
            for id in damaged {
                if !listing.contains_key(&id) {
                    if filter.selects_every_app_and_kind() {
                        selection.orphans.push(id);
                    } else {
                        selection.undecided.push(id);
                    }
                }
            }
        }
        for (key, state) in segments {
            match state {
                ScannedSegment::Rejected => {}
                ScannedSegment::Complete(acc) => {
                    let overlaps = self.open.contains(&key)
                        || SystemTime::from(acc.started.at) >= filter.from
                        || SystemTime::from(acc.last_at) >= filter.from
                        || (segments_with_damage.contains(&key)
                            && self.may_last_until(key, filter.from)?);
                    if overlaps {
                        selection.segments.push(SelectedSegment::Complete { key, acc });
                    }
                }
                ScannedSegment::NeedsLookup => match self.start_of(key)? {
                    Start::Later => {}
                    Start::Damaged => {
                        if filter.selects_every_app_and_kind() {
                            selection.segments.push(SelectedSegment::DamagedStart(key));
                        } else {
                            selection.undecided.push(key.0);
                        }
                    }
                    Start::Intact(started) => {
                        if filter.admits_start(
                            started.start.kind,
                            &started.start.app,
                            started.at.into(),
                        ) && (SystemTime::from(started.at) >= filter.from
                            || self.may_last_until(key, filter.from)?)
                        {
                            selection.segments.push(SelectedSegment::NeedsSummary { key, started });
                        }
                    }
                },
            }
        }
        Ok(selection)
    }

    /// The start of the segment `key`. A damaged start is logged.
    fn start_of(&self, key: SegmentKey) -> Result<Start, StoreError> {
        match self.reader.started(key) {
            Ok(Some(started)) => Ok(Start::Intact(started)),
            Ok(None) if !self.reader.has_segment(key)? => Ok(Start::Later),
            Ok(None) => {
                warn!(segment = %key, "a desktop capture segment doesn't have a start");
                Ok(Start::Damaged)
            }
            Err(err) if err.is_damage() => {
                warn!(%err, segment = %key, "a desktop capture segment has a damaged start");
                Ok(Start::Damaged)
            }
            Err(err) => Err(err),
        }
    }

    /// Scans `records` once from `filter.from` on, accumulating full segment summaries for
    /// segments whose start appears in the scan and collecting damaged record IDs.
    fn scan_range(&self, filter: &SegmentFilter) -> Result<RangeScan, StoreError> {
        // Every segment that overlaps the range is open, or has a record in the range or after
        // it: its start, a snapshot, or its end.
        let mut scan = RangeScan::default();
        for raw in self.reader.intact_key_records_from(Some(schema::first_key_at(filter.from))) {
            let raw = raw?;
            let head = match raw.head() {
                Ok(head) => head,
                Err(err) if err.is_damage() => {
                    warn!(%err, record = %raw.id, "skipped a damaged desktop capture record");
                    scan.damaged.insert(raw.id);
                    continue;
                }
                Err(err) => return Err(err),
            };
            let seg = head.segment;
            match head.body {
                BodyKind::SegmentStarted(_) if raw.id == seg.0 => match raw.record() {
                    Ok(record) => {
                        let StoredBody::SegmentStarted(start) = record.body else {
                            scan.segments.entry(seg).or_insert(ScannedSegment::NeedsLookup);
                            continue;
                        };
                        let state = if filter.admits_start(start.kind, &start.app, record.at.into())
                        {
                            ScannedSegment::Complete(SegmentAccum::new(Started {
                                at: record.at,
                                start,
                            }))
                        } else {
                            ScannedSegment::Rejected
                        };
                        scan.segments.insert(seg, state);
                    }
                    Err(err) if err.is_damage() => {
                        warn!(%err, record = %raw.id, "skipped a damaged desktop capture record");
                        scan.damaged.insert(raw.id);
                        scan.segments.entry(seg).or_insert(ScannedSegment::NeedsLookup);
                    }
                    Err(err) => return Err(err),
                },
                BodyKind::Observed(observed) => match scan.segments.get_mut(&seg) {
                    Some(ScannedSegment::Complete(acc)) => {
                        acc.last_at = head.at;
                        acc.snapshots = acc.snapshots.saturating_add(1);
                        acc.latest_seen = Some(Seen {
                            id: raw.id,
                            at: head.at.into(),
                            hash: observed.hash,
                            trigger: observed.trigger,
                            nodes: observed.nodes,
                        });
                    }
                    Some(ScannedSegment::Rejected | ScannedSegment::NeedsLookup) => {}
                    None => {
                        scan.segments.insert(seg, ScannedSegment::NeedsLookup);
                    }
                },
                BodyKind::SegmentEnded => match scan.segments.get_mut(&seg) {
                    Some(ScannedSegment::Complete(acc)) => {
                        acc.last_at = head.at;
                        acc.ended = Some(head.at.into());
                    }
                    Some(ScannedSegment::Rejected | ScannedSegment::NeedsLookup) => {}
                    None => {
                        scan.segments.insert(seg, ScannedSegment::NeedsLookup);
                    }
                },
                BodyKind::SegmentStarted(_) => {
                    scan.segments.entry(seg).or_insert(ScannedSegment::NeedsLookup);
                }
            }
        }
        for &open_key in &self.open {
            scan.segments.entry(open_key).or_insert(ScannedSegment::NeedsLookup);
        }
        Ok(scan)
    }

    /// The newest `limit` segments, by their start, that overlap the filter's time range,
    /// oldest first. A damaged segment is logged and left out.
    pub fn newest_segments(
        &self,
        filter: &SegmentFilter,
        limit: usize,
    ) -> Result<Vec<SegmentSummary>, StoreError> {
        if limit == 0 || filter.matches_nothing() {
            return Ok(Vec::new());
        }
        let mut segments = Vec::new();
        // A segment whose key is at `filter.from` or later started in the range or after it.
        // The older segments that overlap the range are open or have a record in the range,
        // and the store finds them by scanning `records` from `filter.from` on.
        let boundary = SegmentKey(schema::first_key_at(filter.from));
        let mut newest = self.reader.segments_newest_first();
        for key in newest.by_ref() {
            let key = match key {
                Ok(key) => key,
                Err(err) if err.is_damage() => {
                    warn!(%err, "skipped a malformed desktop capture segment key");
                    continue;
                }
                Err(err) => return Err(err),
            };
            if segments.len() >= limit || key < boundary {
                break;
            }
            if let Some(started) = skip_damage(self.admitted(key, filter), key)? {
                segments.push(self.summarize(key, started)?);
            }
        }
        drop(newest);
        if segments.len() < limit {
            let older = self.older_segment_keys(boundary)?;
            for key in older.into_iter().rev() {
                if segments.len() >= limit {
                    break;
                }
                if let Some(started) = skip_damage(self.admitted(key, filter), key)? {
                    segments.push(self.summarize(key, started)?);
                }
            }
        }
        segments.reverse();
        Ok(segments)
    }

    /// Segment keys strictly before `boundary` that are open or have an intact record at or after
    /// `boundary`.
    fn older_segment_keys(&self, boundary: SegmentKey) -> Result<BTreeSet<SegmentKey>, StoreError> {
        let mut keys = BTreeSet::new();
        for raw in self.reader.intact_key_records_from(Some(boundary.0)) {
            let raw = raw?;
            match raw.head() {
                Ok(head) if head.segment < boundary => {
                    keys.insert(head.segment);
                }
                Ok(_) => {}
                Err(err) if err.is_damage() => {
                    warn!(%err, record = %raw.id, "skipped a damaged desktop capture record");
                }
                Err(err) => return Err(err),
            }
        }
        keys.extend(self.open.iter().copied().filter(|&key| key < boundary));
        Ok(keys)
    }

    /// The active segments, dialogs, and notifications between `since` and `now`, with the text
    /// of each dialog cut to `dialog_text_bytes`.
    pub fn recent_activity(
        &self,
        since: SystemTime,
        now: SystemTime,
        dialog_text_bytes: usize,
    ) -> Result<RecentActivity, StoreError> {
        if since > now {
            return Ok(RecentActivity::default());
        }
        let filter = SegmentFilter {
            from: since,
            to: now,
            app: None,
            kinds: RECENT_ACTIVITY_KINDS,
        };
        let scan = self.scan_range(&filter)?;
        let mut activity = RecentActivity::default();
        for (key, state) in scan.segments {
            match state {
                ScannedSegment::Rejected => {}
                ScannedSegment::Complete(acc) => {
                    if !(self.open.contains(&key)
                        || SystemTime::from(acc.started.at) >= filter.from
                        || SystemTime::from(acc.last_at) >= filter.from)
                    {
                        continue;
                    }
                    let Summarized {
                        summary: segment,
                        latest_seen: latest,
                    } = acc.finish(key, &self.open);
                    if segment.kind == SegmentKind::Dialog {
                        let text = self.dialog_text(key, latest, dialog_text_bytes);
                        activity.dialogs.push(DialogText { segment, text });
                    } else {
                        activity.segments.push(segment);
                    }
                }
                ScannedSegment::NeedsLookup => {
                    let Some(started) = skip_damage(self.admitted(key, &filter), key)? else {
                        continue;
                    };
                    if started.start.kind == SegmentKind::Dialog {
                        let mut latest = None;
                        let segment =
                            self.summarize_with(key, started, |seen| latest = Some(seen))?;
                        let text = self.dialog_text(key, latest, dialog_text_bytes);
                        activity.dialogs.push(DialogText { segment, text });
                    } else {
                        activity.segments.push(self.summarize(key, started)?);
                    }
                }
            }
        }
        Ok(activity)
    }

    /// The plain text of a dialog's latest snapshot, cut to `bytes`. Empty when the dialog
    /// doesn't have a snapshot, or when the store can't read the dialog's tree.
    fn dialog_text(&self, dialog: SegmentKey, latest: Option<Seen>, bytes: usize) -> String {
        let Some(latest) = latest else {
            return String::new();
        };
        match self.root(dialog, &latest) {
            Ok(root) => render_plain(&root, bytes).text,
            Err(err) => {
                warn!(?err, segment = %dialog, "could not read a dialog's text");
                String::new()
            }
        }
    }

    /// Reads one snapshot of a segment. `None` when the segment or the snapshot is unknown.
    #[cfg(test)]
    pub fn read(
        &self,
        segment: SegmentKey,
        which: Which,
    ) -> Result<Option<super::model::SnapshotRead>, StoreError> {
        let Some(Chosen {
            segment: summary,
            seen,
        }) = self.chosen(segment, which)?
        else {
            return Ok(None);
        };
        Ok(Some(super::model::SnapshotRead {
            root: self.root(segment, &seen)?,
            segment: summary,
            record: seen.id,
            at: seen.at,
        }))
    }

    /// Reads one snapshot as text of at most `max_bytes`. `id` names a segment or one of its
    /// snapshots. Without `which`, the read takes the snapshot that `id` names, or the latest
    /// snapshot when `id` names a segment. `None` when the segment or the snapshot is unknown.
    pub fn read_text_by_id(
        &self,
        id: Uuid,
        which: Option<Which>,
        max_bytes: usize,
    ) -> Result<Option<SnapshotText>, StoreError> {
        let (segment, which) = match snapshot_segment(&self.reader, id)? {
            Some(segment) => (segment, which.unwrap_or(Which::Record(id))),
            None => (SegmentKey(id), which.unwrap_or(Which::Latest)),
        };
        self.read_text(segment, which, max_bytes)
    }

    /// Reads one snapshot of a segment as text of at most `max_bytes`. `None` when the segment
    /// or the snapshot is unknown.
    fn read_text(
        &self,
        segment: SegmentKey,
        which: Which,
        max_bytes: usize,
    ) -> Result<Option<SnapshotText>, StoreError> {
        let Some(Chosen {
            segment: summary,
            seen,
        }) = self.chosen(segment, which)?
        else {
            return Ok(None);
        };
        let rendered = render(&self.root(segment, &seen)?, max_bytes);
        Ok(Some(SnapshotText {
            segment: summary,
            record: seen.id,
            at: seen.at,
            text: rendered.text,
            truncated: rendered.completeness == Completeness::Truncated,
        }))
    }

    /// The snapshot of a segment that `which` names, with the segment's summary.
    fn chosen(&self, segment: SegmentKey, which: Which) -> Result<Option<Chosen>, StoreError> {
        let Some(started) = self.reader.started(segment)? else {
            return Ok(None);
        };
        let mut chosen = None;
        let summary = self.summarize_with(segment, started, |seen| match which {
            Which::First => {
                chosen.get_or_insert(seen);
            }
            Which::Latest => chosen = Some(seen),
            Which::Record(id) => {
                if seen.id == id {
                    chosen = Some(seen);
                }
            }
        })?;
        Ok(chosen.map(|seen| Chosen {
            segment: summary,
            seen,
        }))
    }

    /// The tree that a snapshot of `segment` observed.
    fn root(&self, segment: SegmentKey, seen: &Seen) -> Result<Node, StoreError> {
        let key = ContentKey {
            segment,
            hash: seen.hash,
        };
        Ok(decode(&tree::tree(&self.reader, key)?)?)
    }

    /// Lists the snapshots of the segment that `id` names: the segment, or one of its snapshots.
    /// `None` when the segment is unknown.
    pub fn snapshots(&self, id: Uuid) -> Result<Option<SegmentSnapshots>, StoreError> {
        let segment = named_segment(&self.reader, id)?;
        let Some(started) = self.reader.started(segment)? else {
            return Ok(None);
        };
        let mut snapshots = Vec::new();
        let mut previous = None;
        let summary = self.summarize_with(segment, started, |seen| {
            snapshots.push(SnapshotSummary {
                record: seen.id,
                at: seen.at,
                trigger: seen.trigger,
                nodes: seen.nodes,
                same_as_previous: previous == Some(seen.hash),
            });
            previous = Some(seen.hash);
        })?;
        Ok(Some(SegmentSnapshots {
            segment: summary,
            snapshots,
        }))
    }

    /// The totals of the segments that the filter admits and that overlap the filter's time
    /// range, per application. A segment that is still open lasts until the end of the range.
    ///
    /// A damaged segment is logged and left out of the totals. [`Tally::damaged`] counts the
    /// damaged segments and records that a deletion by the filter removes.
    pub fn tally(&self, filter: &SegmentFilter) -> Result<Tally, StoreError> {
        let selection = self.select_for_filter(filter)?;
        let mut totals = Totals::default();
        let mut damaged = selection.orphans.len();
        for segment in selection.segments {
            match segment {
                SelectedSegment::Complete { key, acc } => {
                    totals.add(acc.finish(key, &self.open).summary, filter.to);
                }
                SelectedSegment::NeedsSummary { key, started } => {
                    totals.add(self.summarize(key, started)?, filter.to);
                }
                SelectedSegment::DamagedStart(_) => {
                    damaged += 1;
                }
            }
        }
        Ok(totals.into_tally(damaged))
    }

    /// The last record that observed a search hit's content, when the hit's segment passes
    /// `filter` and overlaps the filter's time range.
    pub fn admit(&self, key: ContentKey, filter: &SegmentFilter) -> Result<Matched, StoreError> {
        if filter.matches_nothing() {
            return Ok(Matched::Excluded);
        }
        let Some(started) = self.reader.started(key.segment)? else {
            return Ok(Matched::NoSegment);
        };
        if !filter.admits_start(started.start.kind, &started.start.app, started.at.into()) {
            return Ok(Matched::Excluded);
        }
        let is_open = self.open.contains(&key.segment);
        let starts_in_range = SystemTime::from(started.at) >= filter.from;
        let mut checked_overlap = is_open || starts_in_range;
        // One reverse scan checks the segment's newest intact record to see whether the segment
        // lasted until `filter.from`, and finds the newest intact observation of `key.hash`.
        for headed in self.reader.intact_heads_after_start(key.segment).rev() {
            let headed = headed?;
            if !checked_overlap {
                if SystemTime::from(headed.head.at) < filter.from {
                    return Ok(Matched::Excluded);
                }
                checked_overlap = true;
            }
            if let Some(seen) = Seen::of(&headed)
                && seen.hash == key.hash
            {
                return Ok(Matched::Found(MatchedRecord {
                    segment: started.into_info(),
                    record: seen.id,
                    at: seen.at,
                }));
            }
        }
        if !checked_overlap {
            return Ok(Matched::Excluded);
        }
        Ok(Matched::NoObservation)
    }

    /// The start of a segment, when the filter admits the segment and the segment overlaps the
    /// filter's time range.
    fn admitted(
        &self,
        key: SegmentKey,
        filter: &SegmentFilter,
    ) -> Result<Option<Started>, StoreError> {
        let Some(started) = self.reader.started(key)? else {
            // The snapshot doesn't hold the segment's start. When the snapshot doesn't hold any
            // other record of the segment either, the segment started after the snapshot was
            // taken.
            if !self.reader.has_segment(key)? {
                return Ok(None);
            }
            return Err(StoreError::Corrupt("a segment doesn't have a start"));
        };
        if !filter.admits_start(started.start.kind, &started.start.app, started.at.into()) {
            return Ok(None);
        }
        if SystemTime::from(started.at) < filter.from && !self.lasts_until(key, filter.from)? {
            return Ok(None);
        }
        Ok(Some(started))
    }

    /// Summarizes a segment without constructing [`Seen`] observations.
    fn summarize(&self, key: SegmentKey, started: Started) -> Result<SegmentSummary, StoreError> {
        let mut ended = None;
        let mut last = started.at;
        let mut snapshots: u32 = 0;
        for headed in self.reader.intact_heads_after_start(key) {
            let headed = headed?;
            last = headed.head.at;
            match headed.head.body {
                BodyKind::SegmentEnded => ended = Some(headed.head.at.into()),
                BodyKind::Observed(_) => snapshots = snapshots.saturating_add(1),
                BodyKind::SegmentStarted(_) => {}
            }
        }
        if ended.is_none() && !self.open.contains(&key) {
            ended = Some(last.into());
        }
        let SegmentStart {
            kind,
            app,
            title,
            url,
        } = started.start;
        Ok(SegmentSummary {
            key,
            kind,
            app,
            title,
            url,
            started: started.at.into(),
            ended,
            snapshots,
        })
    }

    /// Summarizes a segment, and hands each of its snapshots to `on_seen` in order.
    ///
    /// A segment that is not open and doesn't have an end record belongs to a helper run that is
    /// over, so the summary ends the segment at its last intact record. A damaged record is
    /// logged and left out.
    fn summarize_with(
        &self,
        key: SegmentKey,
        started: Started,
        mut on_seen: impl FnMut(Seen),
    ) -> Result<SegmentSummary, StoreError> {
        let mut ended = None;
        let mut last = started.at;
        let mut snapshots: u32 = 0;
        for headed in self.reader.intact_heads_after_start(key) {
            let headed = headed?;
            last = headed.head.at;
            if headed.head.body == BodyKind::SegmentEnded {
                ended = Some(headed.head.at.into());
            } else if let Some(observation) = Seen::of(&headed) {
                snapshots = snapshots.saturating_add(1);
                on_seen(observation);
            }
        }
        if ended.is_none() && !self.open.contains(&key) {
            ended = Some(last.into());
        }
        let SegmentStart {
            kind,
            app,
            title,
            url,
        } = started.start;
        Ok(SegmentSummary {
            key,
            kind,
            app,
            title,
            url,
            started: started.at.into(),
            ended,
            snapshots,
        })
    }

    /// Whether `segment` is open or ended at `from` or later.
    ///
    /// The last record of an ended segment is the segment's end. A finished helper run can leave
    /// a segment without an end, and [`Self::summarize`] ends that segment at its last intact
    /// record.
    fn lasts_until(&self, segment: SegmentKey, from: SystemTime) -> Result<bool, StoreError> {
        if self.open.contains(&segment) {
            return Ok(true);
        }
        let last = self.reader.last_intact_head(segment)?;
        Ok(last.is_some_and(|last| SystemTime::from(last.head.at) >= from))
    }

    /// Whether `segment` can be open or can have ended at `from` or later. A segment whose last
    /// record is damaged can have ended at any time.
    fn may_last_until(&self, segment: SegmentKey, from: SystemTime) -> Result<bool, StoreError> {
        if self.open.contains(&segment) {
            return Ok(true);
        }
        match self.reader.last_head(segment) {
            Ok(last) => Ok(SystemTime::from(last.head.at) >= from),
            Err(err) if err.is_damage() => {
                warn!(%err, %segment, "a desktop capture segment has a damaged last record");
                Ok(true)
            }
            Err(err) => Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::thread;
    use std::time::{Duration, Instant};

    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::super::write;
    use super::*;
    use crate::desktop_capture::testing::records::everything;
    use crate::desktop_capture::testing::{HOST, dir};

    /// How long a paused read waits for a write that runs during the pause.
    const WRITE_WAIT: Duration = Duration::from_millis(200);

    struct Store {
        keyspaces: Keyspaces,
        open: OpenSegments,
        _dir: TempDir,
    }

    #[fixture]
    fn store(dir: TempDir) -> Store {
        Store {
            keyspaces: Keyspaces::open(dir.path(), HOST).expect("open"),
            open: OpenSegments::default(),
            _dir: dir,
        }
    }

    fn start() -> SegmentStart {
        SegmentStart {
            kind: SegmentKind::Active,
            app: "gedit".to_owned(),
            title: "brief".to_owned(),
            url: None,
        }
    }

    /// Where a read pauses.
    #[derive(Clone, Copy)]
    enum Pause {
        BeforeSnapshot,
        AfterSnapshot,
    }

    /// Lists every segment in a view whose creation pauses at `pause` while `write` runs.
    ///
    /// The view resumes when `write` finishes, or after [`WRITE_WAIT`] when `write` waits for the
    /// view.
    fn list_during(
        store: &Store,
        pause: Pause,
        write: impl FnOnce() + Send,
    ) -> Vec<SegmentSummary> {
        let (paused_tx, paused) = mpsc::channel();
        let (resume, resumed) = mpsc::channel::<()>();
        store.keyspaces.wrap_next_snapshot(move |take| {
            let wait = move || {
                paused_tx.send(()).expect("send the pause");
                let _ = resumed.recv();
            };
            match pause {
                Pause::BeforeSnapshot => {
                    wait();
                    take()
                }
                Pause::AfterSnapshot => {
                    let snapshot = take();
                    wait();
                    snapshot
                }
            }
        });
        thread::scope(|scope| {
            let read =
                scope.spawn(|| View::new(&store.keyspaces, &store.open).segments(&everything()));
            paused.recv().expect("the view pauses");
            let write = scope.spawn(write);
            let deadline = Instant::now() + WRITE_WAIT;
            while !write.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            resume.send(()).expect("resume the view");
            write.join().expect("the write");
            read.join().expect("the read").expect("segments")
        })
    }

    /// A view reads a segment as open when the segment ends after the view's snapshot, even
    /// when the end leaves the open segments while the view is being created.
    #[rstest]
    fn a_segment_that_ends_during_a_view_reads_as_open(store: Store) {
        let segment = write::start(&store.keyspaces, &store.open, SystemTime::now(), &start())
            .expect("start");

        let listed = list_during(&store, Pause::AfterSnapshot, || {
            write::end(&store.keyspaces, &store.open, segment.key, SystemTime::now()).expect("end");
        });

        let listed: Vec<_> = listed.iter().map(|summary| (summary.key, summary.ended)).collect();
        assert_eq!(listed, [(segment.key, None)]);
    }

    /// A segment that starts while a view is being created is left out of the view or reads as
    /// open.
    #[rstest]
    fn a_segment_that_starts_during_a_view_does_not_read_as_ended(store: Store) {
        let listed = list_during(&store, Pause::BeforeSnapshot, || {
            write::start(&store.keyspaces, &store.open, SystemTime::now(), &start())
                .expect("start");
        });

        assert!(listed.iter().all(|summary| summary.ended.is_none()), "{listed:?}");
    }

    /// A segment can start after a listing takes its snapshot and end before the listing reads
    /// the segment. The listing leaves out such a segment.
    #[rstest]
    fn a_segment_that_starts_and_ends_during_a_listing_is_left_out(store: Store) {
        let Store {
            keyspaces, open, ..
        } = &store;
        let view = View::new(keyspaces, open);
        let segment = write::start(keyspaces, open, SystemTime::now(), &start()).expect("start");
        write::end(keyspaces, open, segment.key, SystemTime::now()).expect("end");

        let admitted = view.admitted(segment.key, &everything()).expect("admitted");
        drop(view);
        assert!(admitted.is_none());
    }

    fn named_start(app: &str, title: &str) -> SegmentStart {
        SegmentStart {
            kind: SegmentKind::Active,
            app: app.to_owned(),
            title: title.to_owned(),
            url: None,
        }
    }

    fn append_observation(keyspaces: &Keyspaces, segment: SegmentKey, at: SystemTime, tag: u8) {
        let body = StoredBody::Observed {
            hash: ContentHash([tag; 32]),
            trigger: Some(Trigger::Polled),
            read_us: 1,
            nodes: 1,
        };
        keyspaces.append(segment, at.into(), body).expect("observe");
    }

    /// Pre-boundary spanning and open segments have keys strictly below `first_key_at(filter.from)`,
    /// so `scan_range` classifies them as `NeedsLookup` and every range query resolves them.
    #[rstest]
    fn scan_range_needs_lookup_resolves_pre_boundary_spanning_and_open_segments(store: Store) {
        let Store {
            keyspaces, open, ..
        } = &store;
        let t0 = SystemTime::now();
        let from = t0 + Duration::from_secs(10);
        let t1 = t0 + Duration::from_secs(20);
        let t2 = t0 + Duration::from_secs(30);
        let to = t0 + Duration::from_secs(40);
        let boundary = schema::first_key_at(from);

        let ended_before = write::start(keyspaces, open, t0, &named_start("gedit", "ended-before"))
            .expect("start")
            .key;
        append_observation(keyspaces, ended_before, t0, 1);
        write::end(keyspaces, open, ended_before, t0).expect("end");

        let spanning_snap =
            write::start(keyspaces, open, t0, &named_start("gedit", "spanning-snap"))
                .expect("start")
                .key;
        append_observation(keyspaces, spanning_snap, t0, 2);

        let spanning_end = write::start(keyspaces, open, t0, &named_start("gedit", "spanning-end"))
            .expect("start")
            .key;
        append_observation(keyspaces, spanning_end, t0, 3);

        let open_before = write::start(keyspaces, open, t0, &named_start("gedit", "open-before"))
            .expect("start")
            .key;
        append_observation(keyspaces, open_before, t0, 4);

        let spanning_other_app =
            write::start(keyspaces, open, t0, &named_start("kate", "spanning-other-app"))
                .expect("start")
                .key;

        // Every pre-boundary segment starts before `first_key_at(from)`.
        for key in [ended_before, spanning_snap, spanning_end, open_before, spanning_other_app] {
            assert!(key.0 < boundary, "{key} must precede boundary {boundary}");
        }

        // Write post-boundary records for the spanning segments and one in-range segment.
        append_observation(keyspaces, spanning_snap, t1, 5);
        write::end(keyspaces, open, spanning_snap, t2).expect("end");
        write::end(keyspaces, open, spanning_end, t2).expect("end");
        append_observation(keyspaces, spanning_other_app, t1, 6);
        write::end(keyspaces, open, spanning_other_app, t2).expect("end");

        let in_range = write::start(keyspaces, open, t1, &named_start("gedit", "in-range"))
            .expect("start")
            .key;
        append_observation(keyspaces, in_range, t1, 7);
        write::end(keyspaces, open, in_range, t2).expect("end");
        assert!(in_range.0 >= boundary, "{in_range} must start at or after boundary {boundary}");

        let all_apps = SegmentFilter {
            from,
            to,
            app: None,
            kinds: Kinds::ALL,
        };
        let gedit_only = SegmentFilter {
            app: Some("gedit".to_owned()),
            ..all_apps
        };

        let view = View::new(keyspaces, open);
        let scan = view.scan_range(&all_apps).expect("scan_range");
        assert!(!scan.segments.contains_key(&ended_before));
        for key in [spanning_snap, spanning_end, open_before, spanning_other_app] {
            assert!(
                matches!(scan.segments.get(&key), Some(ScannedSegment::NeedsLookup)),
                "expected NeedsLookup for {key}",
            );
        }
        assert!(matches!(scan.segments.get(&in_range), Some(ScannedSegment::Complete(_))));

        let listed = view.segments(&all_apps).expect("segments");
        let listed_info: Vec<_> =
            listed.iter().map(|s| (s.title.as_str(), s.snapshots, s.ended)).collect();
        assert_eq!(listed_info, [
            ("spanning-snap", 2, Some(t2)),
            ("spanning-end", 1, Some(t2)),
            ("open-before", 1, None),
            ("spanning-other-app", 1, Some(t2)),
            ("in-range", 1, Some(t2)),
        ]);

        let gedit_listed = view.segments(&gedit_only).expect("gedit segments");
        let gedit_titles: Vec<_> = gedit_listed.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(gedit_titles, ["spanning-snap", "spanning-end", "open-before", "in-range"]);
        let straddling = view.straddling(&gedit_only).expect("straddling");
        assert_eq!(straddling, [spanning_snap, spanning_end, open_before]);

        let tally = view.tally(&all_apps).expect("tally");
        let by_app: Vec<_> = tally
            .apps
            .iter()
            .map(|a| (a.app.as_str(), a.totals.windows, a.totals.snapshots))
            .collect();
        assert_eq!(by_app, [("gedit", 4, 5), ("kate", 1, 1)]);

        let activity = view.recent_activity(from, to, 128).expect("recent_activity");
        let activity_titles: Vec<_> = activity.segments.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(activity_titles, [
            "spanning-snap",
            "spanning-end",
            "open-before",
            "spanning-other-app",
            "in-range",
        ]);

        let selected = view.selected_by(&gedit_only).expect("selected_by");
        drop(view);
        assert_eq!(selected.segments, [spanning_snap, spanning_end, open_before, in_range]);
        assert!(selected.orphans.is_empty());
        assert!(selected.undecided.is_empty());
    }
}
