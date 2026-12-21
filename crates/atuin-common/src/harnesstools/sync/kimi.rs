//! Kimi Code keeps each agent's log of a session at
//! `<home>/sessions/<workspace>/<session>/agents/<agent>/wire.jsonl` (see `kimi::session`).
//! Sync reads the active tip and leaves existing logs untouched.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde_json::Value;

use super::liveness::Start;
use super::{
    AppendOptions, AppendOutcome, Liveness, LocalTip, Processes, ReplaceOutcome, SessionSync,
    Stamp, SyncError, blocking, blocking_liveness, modified,
};
use crate::harnesstools::kimi::session::{KimiState, Reader, locate, split_id};
use crate::harnesstools::kimi::{Kimi, lock_dir, session_root};
use crate::harnesstools::rehydrate::RehydrateMessage;
use crate::harnesstools::session::{Message as _, SessionId};

const PRIVATE: &str = "atuin can't update an existing Kimi Code session";

impl SessionSync for Kimi {
    /// The rows of the log as capture reads them, and the newest of them on the branch Kimi Code
    /// resumes.
    async fn local_tip(&self, id: &str) -> Result<Option<LocalTip>, SyncError> {
        let (root, id) = (session_root(), id.to_owned());
        blocking(move || {
            let Some(path) = locate(&root, &id) else {
                return Ok(None);
            };
            let modified = modified(&path);
            let bytes = std::fs::read(&path)?;
            let mut reader = Reader::new(SessionId::from(id), KimiState::read_for(&path));
            let mut known = HashSet::new();
            for line in bytes.split_inclusive(|b| *b == b'\n') {
                if !line.ends_with(b"\n") || line.trim_ascii().is_empty() {
                    continue;
                }
                let Ok(rows) = reader.read(line) else {
                    continue;
                };
                for row in rows {
                    let Some(row_id) = row.id() else {
                        continue;
                    };
                    known.insert(row_id.to_string());
                }
            }
            Ok(Some(LocalTip {
                native_path: path,
                known_source_ids: known,
                merged: HashMap::new(),
                tip_source_id: reader.tip(),
                stamp: Stamp::of(&bytes),
                modified,
                cwd: reader.cwd(),
                unswitchable: Some(PRIVATE),
            }))
        })
        .await
    }

    /// Whether a Kimi Code process holds the session's lock: `<home>/locks/sessions/<id>.lock`,
    /// naming the process and the host it runs on. Kimi Code leaves the lock behind when it exits
    /// without closing the session, so a lock is stale, as Kimi Code itself takes it, once its
    /// process is gone or it was written before this machine last booted.
    async fn is_live(&self, id: &str, _cwd: Option<&Path>) -> Liveness {
        let (locks, id) = (lock_dir(), id.to_owned());
        blocking_liveness(move || {
            let Some((session, _)) = split_id(&id) else {
                return Liveness::Unknown;
            };
            let host = gethostname().unwrap_or_default();
            let booted = sysinfo::System::boot_time();
            lock_holder(&locks.join(format!("{session}.lock")), &host, booted, &Processes::System)
        })
        .await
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

/// This machine's host name, as Kimi Code writes it in a lock.
fn gethostname() -> Option<String> {
    sysinfo::System::host_name()
}

/// Who holds the lock at `lock`, on host `host`, which booted `booted` seconds after the Unix
/// epoch. A lock that is not there is no holder, and neither is one written before the boot, whose
/// process id may since be another process's. One that can't be read, or that another host wrote
/// (a home shared over the network), may be.
pub(super) fn lock_holder(lock: &Path, host: &str, booted: u64, procs: &Processes) -> Liveness {
    let bytes = match std::fs::read(lock) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Liveness::NotLive,
        Err(_) => return Liveness::Unknown,
    };
    let Ok(record) = serde_json::from_slice::<Value>(&bytes) else {
        return Liveness::Unknown;
    };
    let Some(pid) = record["pid"].as_u64().and_then(|pid| u32::try_from(pid).ok()) else {
        return Liveness::Unknown;
    };
    if record["hostname"].as_str().is_some_and(|written| !written.is_empty() && written != host) {
        return Liveness::Unknown;
    }
    if pid == 0 {
        return Liveness::Unknown;
    }
    // `startedAt` is in milliseconds.
    if record["startedAt"].as_u64().is_some_and(|ms| ms / 1000 < booted) {
        return Liveness::NotLive;
    }
    match procs.running(pid) {
        Ok(Some(process)) => {
            // Kimi allows five seconds of clock skew when it checks for a reused pid.
            if let Some(Start::Epoch(start)) = process.start
                && record["startedAt"]
                    .as_u64()
                    .is_some_and(|ms| start > (ms / 1000).saturating_add(5))
            {
                return Liveness::NotLive;
            }
            Liveness::Live { pid: Some(pid) }
        }
        Ok(None) => Liveness::NotLive,
        Err(_) => Liveness::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::harnesstools::sync::TableEntry;

    fn table(pids: &[u32]) -> Processes {
        Processes::Table(
            pids.iter()
                .map(|&pid| TableEntry {
                    pid,
                    name: "Kimi Code".into(),
                    start_time: if pid == 9 {
                        1100
                    } else {
                        1
                    },
                    ..TableEntry::default()
                })
                .collect(),
        )
    }

    /// This machine booted 1000 s after the epoch; a lock's `startedAt` is in milliseconds.
    const BOOTED: u64 = 1000;

    #[rstest]
    #[case::held(r#"{"pid": 7, "hostname": "here"}"#, Liveness::Live { pid: Some(7) })]
    #[case::held_since_boot(r#"{"pid": 7, "hostname": "here", "startedAt": 1000500}"#, Liveness::Live { pid: Some(7) })]
    #[case::before_boot(
        r#"{"pid": 7, "hostname": "here", "startedAt": 999000}"#,
        Liveness::NotLive
    )]
    #[case::reused(r#"{"pid": 9, "hostname": "here", "startedAt": 1000500}"#, Liveness::NotLive)]
    #[case::stale(r#"{"pid": 8, "hostname": "here"}"#, Liveness::NotLive)]
    #[case::another_host(r#"{"pid": 7, "hostname": "there"}"#, Liveness::Unknown)]
    #[case::no_pid(r#"{"hostname": "here"}"#, Liveness::Unknown)]
    #[case::unreadable("{", Liveness::Unknown)]
    fn a_lock_is_held_while_its_process_runs(#[case] lock: &str, #[case] want: Liveness) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session_1.lock");
        std::fs::write(&path, lock).unwrap();
        assert_eq!(lock_holder(&path, "here", BOOTED, &table(&[7, 9])), want);
    }

    #[rstest]
    fn no_lock_is_no_holder() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session_1.lock");
        assert_eq!(lock_holder(&path, "here", BOOTED, &table(&[7, 9])), Liveness::NotLive);
    }
}
