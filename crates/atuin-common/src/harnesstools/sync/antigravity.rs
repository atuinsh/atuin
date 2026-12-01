//! agy resumes a conversation from its own protobuf store (see `antigravity::session`), which
//! atuin reads around but never writes: a copy that's behind is resumed as it is, or forked.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::Path;

use futures::TryStreamExt as _;

use super::liveness::flock_holder;
use super::{
    AppendOptions, AppendOutcome, Liveness, LocalTip, Processes, ReplaceOutcome, SessionSync,
    Stamp, SyncError, blocking_liveness,
};
use crate::harnesstools::antigravity::session::{
    AntigravitySession, default_root, locate, transcript_path,
};
use crate::harnesstools::antigravity::{Antigravity, app_dir};
use crate::harnesstools::rehydrate::RehydrateMessage;
use crate::harnesstools::session::{Message as _, Session as _, SessionId};
use crate::path::PathBufExt as _;
use crate::sync::BlockingPool;

const PRIVATE: &str = "Antigravity's conversation store can't be written to";

impl SessionSync for Antigravity {
    /// The rows capture reads from the conversation's transcript; agy goes on from its last.
    async fn local_tip(&self, id: &str) -> Result<Option<LocalTip>, SyncError> {
        let root = default_root();
        let Some(native) = locate(&root, id) else {
            return Ok(None);
        };
        // A conversation atuin wrote has no transcript until agy goes on with it.
        let path = transcript_path(&root, id);
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                tokio::fs::read(&native).await?
            }
            Err(err) => return Err(err.into()),
        };
        let modified = tokio::fs::metadata(&native).await.ok().and_then(|m| m.modified().ok());
        let pool = BlockingPool::new(NonZeroUsize::MIN);
        let session = AntigravitySession::open(SessionId::from(id.to_owned()), path.clone(), pool);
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
            unswitchable: Some(PRIVATE),
        }))
    }

    /// Whether an agy process holds the conversation's `flock` on `presence/<id>.lock`, which it
    /// holds while the conversation is open.
    async fn is_live(&self, id: &str, _cwd: Option<&Path>) -> Liveness {
        let lock = app_dir().joined("presence").joined(format!("{id}.lock"));
        blocking_liveness(move || flock_holder(&lock, &Processes::here())).await
    }

    async fn append(
        &self,
        _id: &str,
        _base: &LocalTip,
        _lines: &[RehydrateMessage],
        _options: &AppendOptions<'_>,
    ) -> Result<AppendOutcome, SyncError> {
        Err(SyncError::Unsupported(PRIVATE))
    }

    async fn replace(
        &self,
        _id: &str,
        _base: &LocalTip,
        _branch: &[RehydrateMessage],
        _options: &AppendOptions<'_>,
        _backups: &Path,
    ) -> Result<ReplaceOutcome, SyncError> {
        Err(SyncError::Unsupported(PRIVATE))
    }
}
