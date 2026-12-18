//! What `store pull` and `store push` transfer, and why they refuse.

use atuin_domain::record::{HostId, RecordStatus, RecordTag};

use super::SyncError;
use crate::record::sqlite_store::SkippedCounts;
use crate::settings::SyncMode;

/// What [`Keyed::pull`] downloads.
///
/// [`Keyed::pull`]: super::Keyed::pull
#[derive(Debug, Clone)]
pub enum PullScope {
    /// Download what the remote holds past this store, for every tag or for `tag` only.
    Missing {
        tag: Option<RecordTag>,
    },
    /// Delete every local record, then download every remote record.
    ReplaceLocal {
        host_id: HostId,
    },
}

/// What [`Keyed::push`] uploads.
///
/// [`Keyed::push`]: super::Keyed::push
#[derive(Debug, Clone)]
pub enum PushScope {
    /// Upload what this store holds past the remote in `host`'s series, for every tag or `tag`
    /// only.
    Series {
        host: HostId,
        tag: Option<RecordTag>,
    },
    /// Delete the remote store, then upload every local record.
    ReplaceRemote,
}

/// Why a pull with [`PullScope::ReplaceLocal`] refuses to replace the local store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum ForcePullRefusal {
    /// This many local series hold records above the remote's last record of the series.
    #[display("the remote lacks records of {series} local series")]
    LocalAhead {
        series: usize,
    },
    /// The sync mode never uploads, and this host has local records.
    #[display("the sync mode never uploads, so the records of this machine exist only locally")]
    NeverUploaded,
}

/// The errors that [`Keyed::pull`] returns.
///
/// [`Keyed::pull`]: super::Keyed::pull
#[derive(Debug, thiserror::Error)]
pub enum PullError {
    #[error("refusing to replace the local store: {0}")]
    Refused(ForcePullRefusal),
    #[error(transparent)]
    Sync(#[from] SyncError),
}

/// The errors that [`Keyed::push`] returns.
///
/// [`Keyed::push`]: super::Keyed::push
#[derive(Debug, thiserror::Error)]
pub enum PushError {
    #[error(
        "refusing to replace the remote store: the local store holds skipped records that can't \
         be uploaded again ({} under another key, {} corrupt, {} from a newer version)",
        .0.wrong_key,
        .0.corrupt,
        .0.unknown_version
    )]
    SkippedRecords(SkippedCounts),
    #[error(transparent)]
    Sync(#[from] SyncError),
}

/// Checks that replacing the local store with the remote's records doesn't lose any local records.
pub fn check_force_pull(
    local: &RecordStatus,
    remote: &RecordStatus,
    host_id: HostId,
    mode: SyncMode,
) -> Result<(), ForcePullRefusal> {
    if !mode.uploads() && local.hosts.get(&host_id).is_some_and(|tags| !tags.is_empty()) {
        return Err(ForcePullRefusal::NeverUploaded);
    }

    let ahead: usize = local
        .hosts
        .iter()
        .map(|(host, tags)| {
            let remote_tags = remote.hosts.get(host);
            tags.iter()
                .filter(|&(tag, idx)| {
                    remote_tags.and_then(|heads| heads.get(tag)).is_none_or(|head| idx > head)
                })
                .count()
        })
        .sum();
    if ahead > 0 {
        return Err(ForcePullRefusal::LocalAhead { series: ahead });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use atuin_domain::record::{HostId, RecordSeriesKey, RecordStatus, RecordTag};
    use rstest::rstest;
    use uuid::Uuid;

    use super::{ForcePullRefusal, check_force_pull};
    use crate::settings::SyncMode;

    fn this_host() -> HostId {
        HostId(Uuid::from_u128(1))
    }

    fn other_host() -> HostId {
        HostId(Uuid::from_u128(2))
    }

    fn status(points: &[(HostId, RecordTag, u64)]) -> RecordStatus {
        RecordStatus::from_points(
            points.iter().map(|(host, tag, idx)| (RecordSeriesKey::new(*host, tag.clone()), *idx)),
        )
    }

    #[rstest]
    #[case::in_sync(
        &[(this_host(), RecordTag::History, 4), (other_host(), RecordTag::Kv, 1)],
        &[(this_host(), RecordTag::History, 4), (other_host(), RecordTag::Kv, 1)],
        SyncMode::Full,
        Ok(())
    )]
    #[case::remote_ahead(
        &[(this_host(), RecordTag::History, 2)],
        &[(this_host(), RecordTag::History, 4)],
        SyncMode::Full,
        Ok(())
    )]
    #[case::empty_local_in_download_mode(
        &[],
        &[(other_host(), RecordTag::History, 4)],
        SyncMode::Download,
        Ok(())
    )]
    #[case::other_hosts_only_in_download_mode(
        &[(other_host(), RecordTag::History, 4)],
        &[(other_host(), RecordTag::History, 4)],
        SyncMode::Download,
        Ok(())
    )]
    #[case::own_records_not_uploaded(
        &[(this_host(), RecordTag::History, 5)],
        &[(this_host(), RecordTag::History, 4)],
        SyncMode::Full,
        Err(ForcePullRefusal::LocalAhead { series: 1 })
    )]
    #[case::own_series_missing_on_remote(
        &[(this_host(), RecordTag::History, 0), (this_host(), RecordTag::Kv, 0)],
        &[],
        SyncMode::Upload,
        Err(ForcePullRefusal::LocalAhead { series: 2 })
    )]
    #[case::other_host_ahead(
        &[(other_host(), RecordTag::History, 9)],
        &[(other_host(), RecordTag::History, 4)],
        SyncMode::Full,
        Err(ForcePullRefusal::LocalAhead { series: 1 })
    )]
    #[case::own_records_in_download_mode(
        &[(this_host(), RecordTag::History, 4)],
        &[(this_host(), RecordTag::History, 4)],
        SyncMode::Download,
        Err(ForcePullRefusal::NeverUploaded)
    )]
    fn force_pull_refuses_to_lose_local_records(
        #[case] local: &[(HostId, RecordTag, u64)],
        #[case] remote: &[(HostId, RecordTag, u64)],
        #[case] mode: SyncMode,
        #[case] expected: Result<(), ForcePullRefusal>,
    ) {
        assert_eq!(check_force_pull(&status(local), &status(remote), this_host(), mode), expected);
    }
}
