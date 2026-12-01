//! Atuin reads Droid's transcripts but doesn't write them yet, so a copy that's behind is resumed
//! as it is, or forked.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::Path;

use futures::TryStreamExt as _;

use super::{
    AppendOptions, AppendOutcome, Liveness, LocalTip, ReplaceOutcome, SessionSync, Stamp, SyncError,
};
use crate::harnesstools::droid::Droid;
use crate::harnesstools::droid::session::{DroidSession, default_root, locate};
use crate::harnesstools::rehydrate::RehydrateMessage;
use crate::harnesstools::session::{Message as _, Session as _, SessionId};
use crate::sync::BlockingPool;

const READ_ONLY: &str = "atuin can't write Droid's transcripts yet";

impl SessionSync for Droid {
    /// The rows capture reads from the session's transcript; Droid goes on from its last.
    async fn local_tip(&self, id: &str) -> Result<Option<LocalTip>, SyncError> {
        let Some(native) = locate(&default_root(), id) else {
            return Ok(None);
        };
        let bytes = tokio::fs::read(&native).await?;
        let modified = tokio::fs::metadata(&native).await.ok().and_then(|m| m.modified().ok());
        let pool = BlockingPool::new(NonZeroUsize::MIN);
        let session = DroidSession::open(SessionId::from(id.to_owned()), native.clone(), pool);
        let rows: Vec<_> =
            session.read().try_collect().await.map_err(|e| SyncError::Other(e.to_string()))?;
        let mut known = HashSet::new();
        let (mut tip, mut cwd) = (None, None);
        for row in &rows {
            cwd = row.cwd().or(cwd);
            let Some(row_id) = row.id() else {
                continue;
            };
            known.insert(row_id.to_string());
            tip = Some(row_id.to_string());
        }
        Ok(Some(LocalTip {
            native_path: native,
            known_source_ids: known,
            merged: HashMap::new(),
            tip_source_id: tip,
            stamp: Stamp::of(&bytes),
            modified,
            cwd,
            unswitchable: Some(READ_ONLY),
        }))
    }

    /// Droid leaves no lock or marker for an open session, so a session may always be live.
    async fn is_live(&self, _id: &str, _cwd: Option<&Path>) -> Liveness {
        Liveness::Unknown
    }

    async fn append(
        &self,
        _id: &str,
        _base: &LocalTip,
        _lines: &[RehydrateMessage],
        _options: &AppendOptions<'_>,
    ) -> Result<AppendOutcome, SyncError> {
        Err(SyncError::Unsupported(READ_ONLY))
    }

    async fn replace(
        &self,
        _id: &str,
        _base: &LocalTip,
        _branch: &[RehydrateMessage],
        _options: &AppendOptions<'_>,
        _backups: &Path,
    ) -> Result<ReplaceOutcome, SyncError> {
        Err(SyncError::Unsupported(READ_ONLY))
    }
}
