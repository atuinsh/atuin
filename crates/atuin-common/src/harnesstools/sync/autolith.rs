//! Autolith conversations are read-only in this build: Atuin captures and resumes them, and reads
//! them for catch-up, but does not write them back.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::Path;

use futures::TryStreamExt as _;

use super::{
    AppendOptions, AppendOutcome, Liveness, LocalTip, ReplaceOutcome, SessionSync, Stamp,
    SyncError,
};
use crate::harnesstools::autolith::Autolith;
use crate::harnesstools::autolith::session::{AutolithSession, default_root, locate};
use crate::harnesstools::rehydrate::RehydrateMessage;
use crate::harnesstools::session::{Message as _, Session as _, SessionId};
use crate::path::PathBufExt as _;
use crate::sync::BlockingPool;

const READ_ONLY: &str = "Autolith conversations are read-only";

impl SessionSync for Autolith {
    /// The rows capture reads from the conversation's segment files; Autolith goes on from its
    /// last conversation row.
    async fn local_tip(&self, id: &str) -> Result<Option<LocalTip>, SyncError> {
        let root = default_root();
        let Some(native) = locate(&root, id) else {
            return Ok(None);
        };
        let bytes = tokio::fs::read(&native).await?;
        let modified = tokio::fs::metadata(&native).await.ok().and_then(|m| m.modified().ok());
        let dir = native.parent().map(Path::to_path_buf).unwrap_or_else(|| root.joined(id));
        let pool = BlockingPool::new(NonZeroUsize::MIN);
        let session = AutolithSession::open(SessionId::from(id.to_owned()), dir, pool);
        let rows: Vec<_> =
            session.read().try_collect().await.map_err(|e| SyncError::Other(e.to_string()))?;
        let mut known = HashSet::new();
        let (mut tip, mut cwd) = (None, None);
        for row in &rows {
            let Some(row_id) = row.id() else {
                continue;
            };
            known.insert(row_id.to_string());
            if row.title().is_none() {
                tip = Some(row_id.to_string());
            }
            cwd = row.cwd().or(cwd);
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
