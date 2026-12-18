//! The operations that a sync runs, and the plan that orders them.

use std::cmp::Ordering;

use atuin_domain::record::{Diff, HostId, RecordIdx, RecordSeriesKey, RecordStatus, RecordTag};
use eyre::Result;
use tracing::instrument;

use super::SyncSession;
use super::error::SyncError;

#[derive(Eq, PartialEq, Ord, PartialOrd)]
enum OperationOrder {
    Noop,
    Download,
    Upload,
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
enum TagOrder {
    Packfile,
    Other,
}

#[derive(Eq, PartialEq, Ord, PartialOrd)]
struct OperationSortKey<'a> {
    order: OperationOrder,
    host_id: HostId,
    tag_order: TagOrder,
    tag: &'a RecordTag,
}

fn operation_sort_key(op: &Operation) -> OperationSortKey<'_> {
    match op {
        Operation::Noop { series } => OperationSortKey {
            order: OperationOrder::Noop,
            host_id: series.host_id,
            tag_order: TagOrder::Other,
            tag: &series.tag,
        },
        Operation::Download { series, .. } => {
            // Packfile manifests expand before loose history downloads so that `sync_download`
            // can skip indices that packfiles already populated.
            let tag_order = if series.tag == RecordTag::Packfile {
                TagOrder::Packfile
            } else {
                TagOrder::Other
            };
            OperationSortKey {
                order: OperationOrder::Download,
                host_id: series.host_id,
                tag_order,
                tag: &series.tag,
            }
        }
        Operation::Upload { series, .. } => OperationSortKey {
            order: OperationOrder::Upload,
            host_id: series.host_id,
            tag_order: TagOrder::Other,
            tag: &series.tag,
        },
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

impl SyncSession {
    #[instrument(level = "trace", skip_all, err)]
    pub(super) async fn diff(&self) -> Result<(Vec<Diff>, RecordStatus), SyncError> {
        let local_index = self.store.status().await.map_err(SyncError::local)?;

        let remote_index = self.client.record_status().await.map_err(SyncError::remote)?;

        let diff = local_index.diff(&remote_index);

        Ok((diff, remote_index))
    }

    // Take a diff and resolve it into a set of operations. In theory this could be done as a part of
    // the diffing stage, but it's easier to reason about and test this way. It needs none of the
    // session's state, so it's an associated function rather than a method.
    #[instrument(level = "trace", skip_all, fields(n_diffs = diffs.len()), err)]
    pub(super) fn operations(diffs: Vec<Diff>) -> Result<Vec<Operation>, SyncError> {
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

        // Sort operations into a deterministic order with noops first, downloads before uploads,
        // and packfile downloads before other tags for the same host.
        operations.sort_by(|a, b| operation_sort_key(a).cmp(&operation_sort_key(b)));

        Ok(operations)
    }

    /// Resolves `diffs` into sync operations and schedules download passes for series in
    /// `retry_series` that exist in `remote_index`.
    #[instrument(level = "trace", skip_all, fields(n_diffs = diffs.len()), err)]
    pub(super) fn operations_with_retries(
        diffs: Vec<Diff>,
        remote_index: &RecordStatus,
        retry_series: impl IntoIterator<Item = RecordSeriesKey>,
    ) -> Result<Vec<Operation>, SyncError> {
        let mut operations = Self::operations(diffs)?;
        let mut added = false;

        for series in retry_series {
            let Some(remote) = remote_index.get(&series) else {
                continue;
            };
            let already_downloading = operations.iter().any(|op| {
                matches!(op, Operation::Download { series: existing, .. } if existing == &series)
            });
            if !already_downloading {
                operations.push(Operation::Download { remote, series });
                added = true;
            }
        }

        if added {
            operations.sort_by(|a, b| operation_sort_key(a).cmp(&operation_sort_key(b)));
        }

        Ok(operations)
    }
}
