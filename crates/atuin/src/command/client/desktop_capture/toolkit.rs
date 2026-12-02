//! The `toolkit-accessibility` key in `org.gnome.desktop.interface`, which at-spi2-core reads on
//! every desktop.
//!
//! On at-spi2-core 2.60 and earlier, the key is the only switch that makes Qt applications and
//! Firefox readable.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Output;

use atuin_common::path::PathBufExt as _;
use thiserror::Error;
use tokio::process::Command;

use crate::i18n::fl;

const SCHEMA: &str = "org.gnome.desktop.interface";
const KEY: &str = "toolkit-accessibility";

/// What `gsettings` prints when it falls back to keeping settings in memory, which lasts only as
/// long as the process.
const MEMORY_BACKEND: &str = "'memory' GSettings backend";

/// The state of the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Toolkit {
    /// The machine doesn't have `gsettings` or a schema with the key.
    Absent,
    /// `GSettings` doesn't have a dconf backend, so a value lasts only as long as the `gsettings`
    /// process.
    Unsaved,
    On,
    Off,
}

#[derive(Debug, Error)]
pub enum ToolkitError {
    #[error("{}", fl!("desktop-capture-toolkit-run-failed"))]
    Run(#[source] io::Error),

    #[error("{}", fl!("desktop-capture-toolkit-no-home"))]
    Home(#[source] atuin_common::dirs::HomeError),

    #[error("{}", fl!("desktop-capture-toolkit-set-failed", error = stderr.as_str()))]
    Set {
        stderr: String,
    },

    #[error("{}", fl!("desktop-capture-toolkit-record-failed", path = path.display().to_string()))]
    Record {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Reads the key.
pub async fn read() -> Toolkit {
    if atuin_common::env::var_os("GSETTINGS_BACKEND").is_some_and(|backend| backend == "memory") {
        return Toolkit::Unsaved;
    }
    let Ok(output) = gsettings(&["get", SCHEMA, KEY]).await else {
        return Toolkit::Absent;
    };
    if String::from_utf8_lossy(&output.stderr).contains(MEMORY_BACKEND) {
        return Toolkit::Unsaved;
    }
    if !output.status.success() {
        return Toolkit::Absent;
    }
    match output.stdout.trim_ascii() {
        b"true" => Toolkit::On,
        b"false" => Toolkit::Off,
        _ => Toolkit::Absent,
    }
}

/// Sets the key to `true`.
///
/// The first call records that the key was off so [`restore`] can turn it back off. If setting the
/// key fails, a newly created record is removed.
pub async fn turn_on() -> Result<(), ToolkitError> {
    turn_on_with(record_path()?, || set("true")).await
}

/// Records the pre-setup off state at `record`, runs `enable`, and cleans up a newly created
/// record if `enable` fails.
async fn turn_on_with<F>(record: PathBuf, enable: impl FnOnce() -> F) -> Result<(), ToolkitError>
where
    F: Future<Output = Result<(), ToolkitError>>,
{
    let state = keep_off(record.as_path())?;
    if let Err(err) = enable().await {
        if state == RecordState::Created {
            let _ = std::fs::remove_file(&record);
        }
        return Err(err);
    }
    Ok(())
}

/// Puts back the value that [`turn_on`] kept, and forgets it.
pub async fn restore() -> Result<Restored, ToolkitError> {
    restore_with(record_path()?, || set("false")).await
}

/// The file that records that the key was off before setup turned it on.
///
/// The file lives in Atuin's `desktop-capture` directory, outside the store, because the store's
/// directory tells the MCP server that capture has run.
fn record_path() -> Result<PathBuf, ToolkitError> {
    let dir = atuin_common::dirs::try_desktop_capture_dir().map_err(ToolkitError::Home)?;
    Ok(dir.joined("toolkit-accessibility-before"))
}

/// Whether [`keep_off`] created a new record file or found an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecordState {
    Created,
    Existed,
}

/// Records in `record` that the key was off, unless `record` already exists.
fn keep_off(record: impl AsRef<Path> + Into<PathBuf>) -> Result<RecordState, ToolkitError> {
    let path = record.as_ref();
    if path.exists() {
        return Ok(RecordState::Existed);
    }
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, "false\n"));
    match written {
        Ok(()) => Ok(RecordState::Created),
        Err(source) => Err(ToolkitError::Record {
            path: record.into(),
            source,
        }),
    }
}

/// Turns the key back off using `disable` if `record` exists, then removes `record`.
async fn restore_with<F>(
    record: impl AsRef<Path> + Into<PathBuf>,
    disable: impl FnOnce() -> F,
) -> Result<Restored, ToolkitError>
where
    F: Future<Output = Result<(), ToolkitError>>,
{
    match std::fs::metadata(record.as_ref()) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Restored::Nothing),
        Err(source) => {
            return Err(ToolkitError::Record {
                path: record.into(),
                source,
            });
        }
    }
    disable().await?;
    std::fs::remove_file(record.as_ref()).map_err(|source| ToolkitError::Record {
        path: record.into(),
        source,
    })?;
    Ok(Restored::Off)
}

/// What [`restore`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Restored {
    /// Setup had not changed the key.
    Nothing,
    /// The key is `false` again.
    Off,
}

async fn set(value: &str) -> Result<(), ToolkitError> {
    let output = gsettings(&["set", SCHEMA, KEY, value]).await.map_err(ToolkitError::Run)?;
    if output.status.success() {
        return Ok(());
    }
    Err(ToolkitError::Set {
        stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    })
}

async fn gsettings(args: &[&str]) -> io::Result<Output> {
    Command::new("gsettings").args(args).stdin(std::process::Stdio::null()).output().await
}

#[cfg(test)]
mod tests {
    use atuin_common::env::MockEnv;
    use rstest::rstest;

    use super::*;

    /// With the memory backend, a value set would be gone when `gsettings` exits.
    #[rstest]
    #[tokio::test]
    #[expect(clippy::future_not_send, reason = "the mock environment belongs to this thread")]
    async fn the_memory_backend_keeps_nothing() {
        let env = MockEnv::install();
        env.set("GSETTINGS_BACKEND", "memory");

        assert_eq!(read().await, Toolkit::Unsaved);
    }

    #[rstest]
    #[tokio::test]
    async fn restoring_without_a_record_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();

        let restored = restore_with(dir.path().join("toolkit-accessibility-before"), || async {
            panic!("disable must not run without a record")
        })
        .await
        .unwrap();

        assert_eq!(restored, Restored::Nothing);
    }

    /// The first record stays so a second setup keeps the state recorded before the first setup.
    #[rstest]
    fn the_first_record_stays() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("desktop-capture/toolkit-accessibility-before");
        assert_eq!(keep_off(record.as_path()).unwrap(), RecordState::Created);
        assert_eq!(std::fs::read_to_string(&record).unwrap(), "false\n");

        assert_eq!(keep_off(record.as_path()).unwrap(), RecordState::Existed);
        assert_eq!(std::fs::read_to_string(&record).unwrap(), "false\n");
    }

    /// A failed enable removes a newly created record, but preserves one that already existed.
    #[rstest]
    #[case::fresh_record_removed_on_failure(false, false, false)]
    #[case::existing_record_kept_on_failure(true, false, true)]
    #[case::fresh_record_kept_on_success(false, true, true)]
    #[tokio::test]
    async fn turn_on_only_keeps_the_record_when_appropriate(
        #[case] existed_before: bool,
        #[case] succeeds: bool,
        #[case] exists_after: bool,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("desktop-capture/toolkit-accessibility-before");
        if existed_before {
            keep_off(record.as_path()).unwrap();
        }

        let result = turn_on_with(record.clone(), || async move {
            if succeeds {
                Ok(())
            } else {
                Err(ToolkitError::Set {
                    stderr: "failed".to_owned(),
                })
            }
        })
        .await;

        assert_eq!(result.is_ok(), succeeds);
        assert_eq!(record.exists(), exists_after);
    }

    /// Repeated `turn_on` followed by repeated `restore` toggles the key cleanly and deletes the
    /// record on the first restore.
    #[rstest]
    #[tokio::test]
    async fn turn_on_and_restore_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("desktop-capture/toolkit-accessibility-before");
        let mut calls = Vec::new();

        turn_on_with(record.clone(), || {
            calls.push("true");
            async { Ok(()) }
        })
        .await
        .unwrap();
        assert!(record.exists());

        turn_on_with(record.clone(), || {
            calls.push("true");
            async { Ok(()) }
        })
        .await
        .unwrap();
        assert!(record.exists());

        let first_restore = restore_with(record.clone(), || {
            calls.push("false");
            async { Ok(()) }
        })
        .await
        .unwrap();
        assert_eq!(first_restore, Restored::Off);
        assert!(!record.exists());

        let second_restore = restore_with(record.clone(), || {
            calls.push("false");
            async { Ok(()) }
        })
        .await
        .unwrap();
        assert_eq!(second_restore, Restored::Nothing);
        assert!(!record.exists());
        assert_eq!(calls, ["true", "true", "false"]);
    }

    /// When disabling the key fails during restore, the record stays on disk so a later retry can
    /// turn the key back off.
    #[rstest]
    #[tokio::test]
    async fn failed_restore_keeps_the_record_for_retry() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("desktop-capture/toolkit-accessibility-before");
        turn_on_with(record.clone(), || async { Ok(()) }).await.unwrap();
        assert!(record.exists());

        let failed = restore_with(record.clone(), || async {
            Err(ToolkitError::Set {
                stderr: "dconf unavailable".to_owned(),
            })
        })
        .await;
        assert!(matches!(failed, Err(ToolkitError::Set { .. })));
        assert!(record.exists());

        let retried = restore_with(record.clone(), || async { Ok(()) }).await.unwrap();
        assert_eq!(retried, Restored::Off);
        assert!(!record.exists());
    }
}
