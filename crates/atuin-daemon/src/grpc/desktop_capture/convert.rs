//! Server-side conversions between the `desktop_capture` protobuf wire types and domain types.

use std::collections::HashSet;
use std::time::{Duration, SystemTime};

use atuin_common::time::SystemTimeExt as _;
use tonic::Status;
use uuid::Uuid;

use super::pb::{
    AppTally, DeleteEverything, DeleteFilter, DeleteRequest, Dialog, ListSegmentsRequest,
    LookupReply, ReadSegmentRequest, ReadSnapshotsRequest, SearchRequest, Segment, SegmentKind,
    Snapshot, SnapshotText, State, TallySegmentsReply, TallySegmentsRequest, Which, delete_request,
};
use crate::desktop_capture::index::IndexError;
use crate::desktop_capture::search::SearchError;
use crate::desktop_capture::store::{
    AppTally as StoredAppTally, AppTotals, DialogText, Kinds, RecordText, SegmentFilter,
    SegmentKind as StoredKind, SegmentSummary, SnapshotSummary, Span, StoreError, Tally,
    TextBudget, Which as StoredWhich,
};
use crate::desktop_capture::{
    CaptureState, DeleteError, RequestError, StorageDeleteError, StoreNotOpen,
};

internal_errors!(IndexError);

impl From<SearchError> for Status {
    fn from(error: SearchError) -> Self {
        match error {
            SearchError::Store(err) => err.into(),
            SearchError::Index(err) => err.into(),
        }
    }
}

impl From<StoreError> for Status {
    fn from(error: StoreError) -> Self {
        match error {
            // A store that closes during a shutdown, or a write that conflicts with a concurrent
            // one, refuses the request only for the moment.
            StoreError::Closed | StoreError::Conflict => Self::unavailable(error.to_string()),
            // The other errors can last. For example, a rewritten store that fails to open fails
            // every request until a later attempt opens the store.
            _ => Self::internal(error.to_string()),
        }
    }
}

impl From<StoreNotOpen> for Status {
    fn from(error: StoreNotOpen) -> Self {
        Self::unavailable(error.to_string())
    }
}

impl From<RequestError> for Status {
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::SupervisorEnded => Self::unavailable(error.to_string()),
            RequestError::StopFile(_) => Self::internal(error.to_string()),
        }
    }
}

impl From<DeleteError> for Status {
    fn from(error: DeleteError) -> Self {
        match &error {
            DeleteError::NotOpen(_) | DeleteError::SupervisorEnded => {
                Self::unavailable(error.to_string())
            }
            DeleteError::Storage(StorageDeleteError::Store(failed))
                if matches!(failed.source, StoreError::Closed | StoreError::Conflict) =>
            {
                Self::unavailable(error.to_string())
            }
            DeleteError::Storage(_) => Self::internal(error.to_string()),
        }
    }
}

/// What a status reply says about the state of capture.
pub(super) struct StateReply {
    pub state: State,
    pub error: String,
}

impl From<CaptureState> for StateReply {
    fn from(state: CaptureState) -> Self {
        match state {
            CaptureState::Failed { error } => Self {
                state: State::Failed,
                error,
            },
            state => Self {
                state: State::from(&state),
                error: String::new(),
            },
        }
    }
}

impl From<&CaptureState> for State {
    fn from(state: &CaptureState) -> Self {
        match state {
            CaptureState::Disabled => Self::Disabled,
            CaptureState::NoApps => Self::NoApps,
            CaptureState::Stopped => Self::Stopped,
            CaptureState::Starting => Self::Starting,
            CaptureState::Running => Self::Running,
            CaptureState::NeedsPermission => Self::NeedsPermission,
            CaptureState::NoDesktop => Self::NoDesktop,
            CaptureState::ScreenLocked => Self::ScreenLocked,
            CaptureState::Failed { .. } => Self::Failed,
        }
    }
}

impl From<StoredKind> for SegmentKind {
    fn from(kind: StoredKind) -> Self {
        match kind {
            StoredKind::Active => Self::Active,
            StoredKind::Dialog => Self::Dialog,
            StoredKind::Background => Self::Background,
            StoredKind::Notification => Self::Notification,
        }
    }
}

/// The stored kind of a request's segment kind.
fn stored_kind(kind: i32) -> Result<StoredKind, Status> {
    match SegmentKind::try_from(kind) {
        Ok(SegmentKind::Active) => Ok(StoredKind::Active),
        Ok(SegmentKind::Dialog) => Ok(StoredKind::Dialog),
        Ok(SegmentKind::Background) => Ok(StoredKind::Background),
        Ok(SegmentKind::Notification) => Ok(StoredKind::Notification),
        Ok(SegmentKind::Unspecified) | Err(_) => {
            Err(Status::invalid_argument(format!("{kind} is not a segment kind")))
        }
    }
}

impl From<SegmentSummary> for Segment {
    fn from(segment: SegmentSummary) -> Self {
        Self {
            id: segment.key.0.to_string(),
            kind: SegmentKind::from(segment.kind).into(),
            app: segment.app,
            title: segment.title,
            url: segment.url,
            started_ms: segment.started.saturating_unix_millis(),
            ended_ms: segment.ended.map(SystemTime::saturating_unix_millis),
            snapshots: segment.snapshots,
        }
    }
}

impl From<SnapshotSummary> for Snapshot {
    fn from(snapshot: SnapshotSummary) -> Self {
        Self {
            record_id: snapshot.record.to_string(),
            at_ms: snapshot.at.saturating_unix_millis(),
            trigger: snapshot
                .trigger
                .map(|trigger| trigger.as_str().to_owned())
                .unwrap_or_default(),
            nodes: snapshot.nodes,
            same_as_previous: snapshot.same_as_previous,
        }
    }
}

impl From<DialogText> for Dialog {
    fn from(dialog: DialogText) -> Self {
        Self {
            segment: Some(dialog.segment.into()),
            text: dialog.text,
        }
    }
}

/// The time of a request's `millis` field named `field`.
pub(super) fn time(field: &str, millis: i64) -> Result<SystemTime, Status> {
    SystemTime::checked_from_unix_millis(millis)
        .ok_or_else(|| Status::invalid_argument(format!("{field} {millis} is out of range")))
}

/// The fields of a request that select segments: a time range, an application, and segment
/// kinds. An absent `to_ms` means now.
struct SegmentQuery {
    from_ms: i64,
    to_ms: Option<i64>,
    app: Option<String>,
    kinds: Vec<i32>,
}

impl TryFrom<SegmentQuery> for SegmentFilter {
    type Error = Status;

    fn try_from(query: SegmentQuery) -> Result<Self, Status> {
        let kinds = if query.kinds.is_empty() {
            Kinds::ALL
        } else {
            query.kinds.into_iter().map(stored_kind).collect::<Result<Kinds, _>>()?
        };
        let from = time("from_ms", query.from_ms)?;
        let to = match query.to_ms {
            Some(to_ms) => {
                let to = time("to_ms", to_ms)?;
                if from > to {
                    return Err(Status::invalid_argument("from_ms is later than to_ms"));
                }
                to
            }
            None => SystemTime::now(),
        };
        Ok(Self {
            from,
            to,
            app: query.app,
            kinds,
        })
    }
}

/// The filter of the request's segments. The request's `limit` is left for the caller.
impl TryFrom<ListSegmentsRequest> for SegmentFilter {
    type Error = Status;

    fn try_from(request: ListSegmentsRequest) -> Result<Self, Status> {
        let ListSegmentsRequest {
            from_ms,
            to_ms,
            app,
            kinds,
            limit: _,
        } = request;
        Self::try_from(SegmentQuery {
            from_ms,
            to_ms,
            app,
            kinds,
        })
    }
}

/// The filter of the request's hits. The request's query and limit are left for the caller.
impl TryFrom<SearchRequest> for SegmentFilter {
    type Error = Status;

    fn try_from(request: SearchRequest) -> Result<Self, Status> {
        let SearchRequest {
            from_ms,
            to_ms,
            app,
            kinds,
            query: _,
            limit: _,
        } = request;
        Self::try_from(SegmentQuery {
            from_ms,
            to_ms,
            app,
            kinds,
        })
    }
}

/// The filter of the segments that the request tallies.
impl TryFrom<TallySegmentsRequest> for SegmentFilter {
    type Error = Status;

    fn try_from(request: TallySegmentsRequest) -> Result<Self, Status> {
        let TallySegmentsRequest {
            from_ms,
            to_ms,
            app,
        } = request;
        Self::try_from(SegmentQuery {
            from_ms,
            to_ms,
            app,
            kinds: Vec::new(),
        })
    }
}

impl From<Tally> for TallySegmentsReply {
    fn from(tally: Tally) -> Self {
        Self {
            apps: tally.apps.into_iter().map(Into::into).collect(),
            from_ms: tally.span.map(|Span { from, .. }| from.saturating_unix_millis()),
            to_ms: tally.span.map(|Span { to, .. }| to.saturating_unix_millis()),
            damaged: tally.damaged,
        }
    }
}

impl From<StoredAppTally> for AppTally {
    fn from(tally: StoredAppTally) -> Self {
        let StoredAppTally {
            app,
            totals:
                AppTotals {
                    windows,
                    notifications,
                    snapshots,
                    duration,
                },
        } = tally;
        Self {
            app,
            windows,
            notifications,
            snapshots,
            duration_ms: i64::try_from(duration.as_millis()).unwrap_or(i64::MAX),
        }
    }
}

impl From<RecordText> for SnapshotText {
    fn from(text: RecordText) -> Self {
        Self {
            record_id: text.record.to_string(),
            text: text.text,
            truncated: text.truncated,
        }
    }
}

impl From<SegmentSummary> for LookupReply {
    fn from(segment: SegmentSummary) -> Self {
        Self {
            segment: Some(segment.into()),
        }
    }
}

/// What a deletion request selects.
pub(super) enum DeleteSelection {
    /// The segments that match the filter.
    Filter(SegmentFilter),
    /// The id of the segment or record to look up before the deletion.
    Id(Uuid),
}

/// The selection of what the request deletes. A request without a selection, and a filter that
/// doesn't set any field, are refused.
impl TryFrom<DeleteRequest> for DeleteSelection {
    type Error = Status;

    fn try_from(request: DeleteRequest) -> Result<Self, Status> {
        match request.selection {
            None => Err(Status::invalid_argument("a deletion must say what it deletes")),
            Some(delete_request::Selection::Id(id)) => parse_id("id", &id).map(Self::Id),
            Some(delete_request::Selection::Everything(DeleteEverything {})) => {
                Ok(Self::Filter(SegmentFilter {
                    from: SystemTime::UNIX_EPOCH,
                    to: end_of_time(),
                    app: None,
                    kinds: Kinds::ALL,
                }))
            }
            Some(delete_request::Selection::Filter(filter)) => filter.try_into().map(Self::Filter),
        }
    }
}

/// The segments that a deletion filter selects. A `to_ms` that is absent selects everything up
/// to the moment of the deletion.
impl TryFrom<DeleteFilter> for SegmentFilter {
    type Error = Status;

    fn try_from(filter: DeleteFilter) -> Result<Self, Status> {
        let DeleteFilter {
            app,
            from_ms,
            to_ms,
        } = filter;
        if app.is_none() && from_ms.is_none() && to_ms.is_none() {
            return Err(Status::invalid_argument(
                "a deletion filter must name an application or a time",
            ));
        }
        let from = match from_ms {
            Some(from_ms) => time("from_ms", from_ms)?,
            None => SystemTime::UNIX_EPOCH,
        };
        let to = match to_ms {
            None => end_of_time(),
            Some(to_ms) => {
                let to = time("to_ms", to_ms)?;
                if from > to {
                    return Err(Status::invalid_argument("from_ms is later than to_ms"));
                }
                to
            }
        };
        Ok(Self {
            from,
            to,
            app,
            kinds: Kinds::ALL,
        })
    }
}

/// The most records that one request to read several snapshots can name.
pub(super) const MAX_SNAPSHOT_RECORDS: usize = 256;

/// The most bytes that the texts of one reply to a read of several snapshots hold together.
pub(super) const MAX_SNAPSHOTS_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// What a request to read several snapshots reads.
pub(super) struct SnapshotsTarget {
    /// The id of a segment, or of one of its snapshots.
    pub id: Uuid,
    /// The records of the snapshots to read.
    pub records: HashSet<Uuid>,
    pub budget: TextBudget,
}

impl TryFrom<ReadSnapshotsRequest> for SnapshotsTarget {
    type Error = Status;

    fn try_from(request: ReadSnapshotsRequest) -> Result<Self, Status> {
        if request.record_ids.len() > MAX_SNAPSHOT_RECORDS {
            return Err(Status::invalid_argument(format!(
                "a read of snapshots names {} records, and it can name at most \
                 {MAX_SNAPSHOT_RECORDS}",
                request.record_ids.len()
            )));
        }
        let records = request.record_ids.iter().map(|id| parse_id("record id", id));
        let total = max_bytes(request.max_total_bytes).min(MAX_SNAPSHOTS_TOTAL_BYTES);
        Ok(Self {
            id: parse_id("id", &request.id)?,
            records: records.collect::<Result<_, _>>()?,
            // The read always returns its first text, so the total also limits each text.
            budget: TextBudget {
                per_text: max_bytes(request.max_bytes).min(total),
                total,
            },
        })
    }
}

/// The longest text for a request's `max_bytes`, where 0 means the whole text.
fn max_bytes(max_bytes: u64) -> usize {
    match max_bytes {
        0 => usize::MAX,
        max => usize::try_from(max).unwrap_or(usize::MAX),
    }
}

/// The UUID in a request's `id` field named `what`.
pub(super) fn parse_id(what: &str, id: &str) -> Result<Uuid, Status> {
    Uuid::parse_str(id).map_err(|err| Status::invalid_argument(format!("{what} {id:?}: {err}")))
}

/// A time later than the time of any record: the last millisecond that the 48-bit time of a
/// UUIDv7 can hold, in the year 10889.
fn end_of_time() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_millis((1 << 48) - 1)
}

/// What a request to read a segment reads.
pub(super) struct ReadTarget {
    /// The id of a segment, or of one of its snapshots.
    pub id: Uuid,
    /// The snapshot to read, among the snapshots of the segment that `id` names. `None` reads the
    /// snapshot that `id` names, or the latest snapshot when `id` names a segment.
    pub which: Option<StoredWhich>,
    /// The longest text to return, in bytes.
    pub max_bytes: usize,
}

impl TryFrom<ReadSegmentRequest> for ReadTarget {
    type Error = Status;

    fn try_from(request: ReadSegmentRequest) -> Result<Self, Status> {
        let id = parse_id("id", &request.id)?;
        let which = match Which::try_from(request.which) {
            Ok(Which::Unspecified) => None,
            Ok(Which::First) => Some(StoredWhich::First),
            Ok(Which::Latest) => Some(StoredWhich::Latest),
            Ok(Which::Record) => {
                Some(StoredWhich::Record(parse_id("record id", &request.record_id)?))
            }
            Err(_) => {
                return Err(Status::invalid_argument(format!(
                    "{} is not a snapshot choice",
                    request.which
                )));
            }
        };
        Ok(Self {
            id,
            which,
            max_bytes: max_bytes(request.max_bytes),
        })
    }
}

/// The number of items for a request's `limit`.
#[must_use]
pub(super) fn limit(limit: u32) -> usize {
    usize::try_from(limit).unwrap_or(usize::MAX)
}

/// The number of hits that a search returns when the request's `limit` is 0.
const DEFAULT_SEARCH_LIMIT: u32 = 20;

/// The most hits that a search returns.
const MAX_SEARCH_LIMIT: u32 = 100;

/// The number of hits for a search request's `limit`.
#[must_use]
pub(super) fn search_limit(limit: u32) -> u32 {
    match limit {
        0 => DEFAULT_SEARCH_LIMIT,
        limit => limit.min(MAX_SEARCH_LIMIT),
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::desktop_capture::store::{DeleteFailed, Deleted};

    const MAX: usize = MAX_SNAPSHOTS_TOTAL_BYTES;

    /// A read of snapshots keeps each text within the read's total, which is at most 16 MiB.
    #[rstest]
    #[case::whole_texts(0, 0, TextBudget { per_text: MAX, total: MAX })]
    #[case::whole_texts_within_a_total(0, 100, TextBudget { per_text: 100, total: 100 })]
    #[case::shorter_texts_than_the_total(10, 100, TextBudget { per_text: 10, total: 100 })]
    #[case::longer_texts_than_the_total(1000, 100, TextBudget { per_text: 100, total: 100 })]
    #[case::a_total_above_the_limit(0, u64::MAX, TextBudget { per_text: MAX, total: MAX })]
    fn read_snapshots_budget(
        #[case] max_bytes: u64,
        #[case] max_total_bytes: u64,
        #[case] expected: TextBudget,
    ) {
        let request = ReadSnapshotsRequest {
            id: Uuid::nil().to_string(),
            record_ids: Vec::new(),
            max_bytes,
            max_total_bytes,
        };

        let target = SnapshotsTarget::try_from(request).expect("a valid request");

        assert_eq!(target.budget, expected);
    }

    #[rstest]
    #[case::closed(StoreError::Closed, tonic::Code::Unavailable)]
    #[case::conflict(StoreError::Conflict, tonic::Code::Unavailable)]
    #[case::damaged(StoreError::Corrupt("a test"), tonic::Code::Internal)]
    #[case::unopened_after_a_rewrite(
        StoreError::Reopen(std::sync::Arc::new(StoreError::Locked)),
        tonic::Code::Internal
    )]
    fn store_errors_keep_their_kind_across_the_boundary(
        #[case] error: StoreError,
        #[case] code: tonic::Code,
    ) {
        assert_eq!(Status::from(error).code(), code);
    }

    #[rstest]
    #[case::closed(StoreError::Closed, tonic::Code::Unavailable)]
    #[case::conflict(StoreError::Conflict, tonic::Code::Unavailable)]
    #[case::corrupt(StoreError::Corrupt("a test"), tonic::Code::Internal)]
    fn delete_store_errors_map_transient_failures_to_unavailable(
        #[case] source: StoreError,
        #[case] code: tonic::Code,
    ) {
        let error = DeleteError::Storage(StorageDeleteError::Store(DeleteFailed {
            deleted: Box::new(Deleted::default()),
            source,
        }));
        assert_eq!(Status::from(error).code(), code);
    }

    #[rstest]
    fn read_target_rejects_unknown_which() {
        let request = ReadSegmentRequest {
            id: Uuid::nil().to_string(),
            which: 99,
            record_id: String::new(),
            max_bytes: 0,
        };
        let status = ReadTarget::try_from(request).err().expect("refused");
        assert_eq!(status.code(), tonic::Code::InvalidArgument);
    }

    #[rstest]
    #[case::inverted_query(1000, Some(500))]
    #[case::nonzero_to_epoch(1, Some(0))]
    fn segment_query_rejects_inverted_range(#[case] from_ms: i64, #[case] to_ms: Option<i64>) {
        let query = SegmentQuery {
            from_ms,
            to_ms,
            app: None,
            kinds: Vec::new(),
        };
        let status = SegmentFilter::try_from(query).unwrap_err();
        assert_eq!(status.code(), tonic::Code::InvalidArgument);
    }

    #[rstest]
    #[case::inverted(Some(1000), Some(500))]
    #[case::nonzero_to_epoch(Some(1), Some(0))]
    fn delete_filter_rejects_inverted_range(
        #[case] from_ms: Option<i64>,
        #[case] to_ms: Option<i64>,
    ) {
        let filter = DeleteFilter {
            app: None,
            from_ms,
            to_ms,
        };
        let status = SegmentFilter::try_from(filter).unwrap_err();
        assert_eq!(status.code(), tonic::Code::InvalidArgument);
    }

    #[rstest]
    fn delete_filter_distinguishes_explicit_epoch_from_unset() {
        let unset = DeleteFilter {
            app: None,
            from_ms: None,
            to_ms: None,
        };
        assert_eq!(
            SegmentFilter::try_from(unset).unwrap_err().code(),
            tonic::Code::InvalidArgument
        );

        let epoch = DeleteFilter {
            app: None,
            from_ms: Some(0),
            to_ms: None,
        };
        let converted = SegmentFilter::try_from(epoch).expect("explicit epoch is valid");
        assert_eq!(converted.from, SystemTime::UNIX_EPOCH);
        assert_eq!(converted.to, end_of_time());
        assert_eq!(converted.app, None);
    }
}
