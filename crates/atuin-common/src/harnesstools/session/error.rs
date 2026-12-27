use std::path::PathBuf;

use crate::fs::tree_watcher::TreeWatcherError;
use crate::harnesstools::session::model::SessionId;
use crate::json::jsonl::JsonlError;

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("harness runtime not found at {0}")]
    NotFound(PathBuf),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum WatchError {
    #[error(transparent)]
    Tree(#[from] TreeWatcherError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error("observing {}: {source}", db.display())]
    Observe {
        db: PathBuf,
        #[source]
        source: crate::db::sqlite::observe::ObserveError,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum MessageError {
    #[error(transparent)]
    Jsonl(#[from] JsonlError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    /// The session's store failed partway, so what was read is not the whole session.
    #[error("the session could not be read to its end")]
    Incomplete,
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error(transparent)]
    Watch(#[from] WatchError),
    #[error("message error in session {session}: {source}")]
    Message {
        session: SessionId,
        #[source]
        source: MessageError,
    },
}
