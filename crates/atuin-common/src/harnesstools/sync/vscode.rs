//! VS Code reopens a chat only from its own chat view, so atuin reads its chat files and never
//! writes them.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroUsize;
use std::path::Path;

use futures::TryStreamExt as _;

use super::{
    AppendOptions, AppendOutcome, Liveness, LocalTip, ReplaceOutcome, SessionSync, Stamp, SyncError,
};
use crate::harnesstools::rehydrate::RehydrateMessage;
use crate::harnesstools::session::{Message as _, Session as _};
use crate::harnesstools::vscode::session::{VscodeSession, locate};
use crate::harnesstools::vscode::{Vscode, user_dir};
use crate::sync::BlockingPool;

const PRIVATE: &str = "VS Code's chats can't be written to";

impl SessionSync for Vscode {
    /// The rows that capture reads from the chat file.
    async fn local_tip(&self, id: &str) -> Result<Option<LocalTip>, SyncError> {
        let Some(path) = locate(&user_dir(), id) else {
            return Ok(None);
        };
        let bytes = tokio::fs::read(&path).await?;
        let modified = tokio::fs::metadata(&path).await.ok().and_then(|m| m.modified().ok());
        let pool = BlockingPool::new(NonZeroUsize::MIN);
        let Some(session) = VscodeSession::open(path.clone(), pool) else {
            return Ok(None);
        };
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
            native_path: path,
            known_source_ids: known,
            merged: HashMap::new(),
            tip_source_id: tip,
            stamp: Stamp::of(&bytes),
            modified,
            cwd,
            unswitchable: Some(PRIVATE),
        }))
    }

    /// VS Code says nothing of which chats a window has open.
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
