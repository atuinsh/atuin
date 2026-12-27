//! Deletions in the encrypted thread stream.

use atuin_common::harnesstools::session::ToolCallId;
use serde::{Deserialize, Serialize};

use super::{AtuinSessionId, HarnessKind, HarnessSession, SourceId};

/// The native identities that a deletion covers. Two installations can assign different record
/// and Atuin ids to the same line. Capture uses these identities to recognize that line again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThreadDeletion {
    /// The exact sessions that the user selected, including any future rows of those sessions.
    Threads(Vec<HarnessSession>),
    /// One line of a session, including every copy of that line captured on another host.
    Message {
        session: HarnessSession,
        source_id: SourceId,
        /// The predecessor lets a child follow the right branch after its parent disappears.
        #[serde(default)]
        parent_source_id: Option<SourceId>,
        /// The lowest thread id seen so far, even if this was its only surviving message.
        #[serde(default)]
        atuin_id: Option<AtuinSessionId>,
        /// If the line set a directory, when it did so (milliseconds). Never retain the path.
        #[serde(default)]
        cwd_at: Option<i64>,
        /// Protect late results even if another unanswered call shares the same id.
        #[serde(default)]
        calls: Vec<ToolCallId>,
    },
}

impl ThreadDeletion {
    /// An older build folds every unrecognized harness into `Unknown`. Deleting under that key
    /// could remove a different agent's thread. Keep the operation for a build that knows it.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        // The push API accepts empty native ids. They match a literal key like any other id.
        let known = |s: &HarnessSession| s.harness != HarnessKind::Unknown;
        match self {
            Self::Threads(threads) => !threads.is_empty() && threads.iter().all(known),
            Self::Message { session, .. } => known(session),
        }
    }

    /// Leave room for encryption, base64 and JSON under the standalone server's 2 MiB request
    /// limit, even when the record is posted on its own. Never split a native identity.
    pub(super) fn payloads(&self) -> Option<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        self.encode_into(1024 * 1024, &mut out)?;
        Some(out)
    }

    fn encode_into(&self, limit: usize, out: &mut Vec<Vec<u8>>) -> Option<()> {
        let bytes = super::AiSessionRecord::Delete(self.clone()).serialize();
        if bytes.len() <= limit {
            out.push(bytes);
            return Some(());
        }
        let Self::Threads(threads) = self else {
            return None;
        };
        if threads.len() < 2 {
            return None;
        }
        let (left, right) = threads.split_at(threads.len() / 2);
        Self::Threads(left.to_vec()).encode_into(limit, out)?;
        Self::Threads(right.to_vec()).encode_into(limit, out)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    /// Both stores read the same positional MessagePack payload. A writer without predecessor
    /// information can still identify the line to remove.
    #[rstest]
    fn a_message_deletion_needs_only_the_native_identities() {
        let body = b"\x81\xa7Message\x92\x92\xaaClaudeCode\xa7example\xa2m2";
        let deletion: ThreadDeletion = rmp_serde::from_slice(body).unwrap();
        assert_eq!(deletion, ThreadDeletion::Message {
            session: HarnessSession {
                harness: HarnessKind::ClaudeCode,
                session: "example".to_owned().into(),
            },
            source_id: "m2".to_owned().into(),
            parent_source_id: None,
            atuin_id: None,
            cwd_at: None,
            calls: Vec::new(),
        });
    }

    #[rstest]
    fn a_large_batch_splits_between_threads_without_losing_any_targets() {
        use rand::SeedableRng as _;
        use rand::distributions::{Alphanumeric, DistString as _};

        use crate::ai_session::AiSessionRecord;

        // Exercise the actual sync limit without creating tens of thousands of sessions.
        let mut rng = rand::rngs::StdRng::seed_from_u64(42);
        let threads: Vec<_> = (0..32)
            .map(|_| HarnessSession {
                harness: HarnessKind::Codex,
                session: Alphanumeric.sample_string(&mut rng, 64 * 1024).into(),
            })
            .collect();
        let deletion = ThreadDeletion::Threads(threads.clone());
        let payloads = deletion.payloads().unwrap();
        assert!(payloads.len() > 1);
        let mut decoded = Vec::new();
        for bytes in payloads {
            assert!(bytes.len() <= 1024 * 1024);
            let AiSessionRecord::Delete(ThreadDeletion::Threads(part)) =
                AiSessionRecord::deserialize(&bytes, &AiSessionRecord::VERSION).unwrap()
            else {
                panic!("wrong record kind")
            };
            decoded.extend(part);
        }
        assert_eq!(decoded, threads);
        assert!(deletion.encode_into(1, &mut Vec::new()).is_none());
    }
}
