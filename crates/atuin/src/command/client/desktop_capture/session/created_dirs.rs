//! The directories that setup created for its login files, such as `~/.config/autostart`.
//! Removal takes out the ones that are empty once setup's files are gone.

use std::io;
use std::path::{Path, PathBuf};

use atuin_common::path::PathBufExt as _;

use super::SessionError;

/// The file in Atuin's `desktop-capture` directory listing the directories created by setup, one
/// per line.
const RECORD: &str = "login-directories";

/// Whether [`remove_empty`] deletes the directory-tracking record after trying to remove the
/// recorded directories.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordCleanup {
    /// Every file removal succeeded, so the record is no longer needed.
    DeleteRecord,
    /// At least one file could not be read or removed, so the record stays for a later retry.
    KeepRecord,
}

/// Creates `dir` and its missing parents, as a shell of the user creates a directory, and notes
/// each directory that it created.
pub fn create(dir: &Path) -> Result<(), SessionError> {
    let created = create_dirs(dir).map_err(|source| SessionError::Write {
        path: dir.to_path_buf(),
        source,
    })?;
    if created.is_empty() {
        return Ok(());
    }
    let record = record_path()?;
    note(&record, &created).map_err(|source| SessionError::Write {
        path: record,
        source,
    })
}

/// Removes each directory that [`create`] created and that is empty now, innermost first.
///
/// A directory that holds anything stays. Deletes the directory-tracking record only when
/// `cleanup` is [`RecordCleanup::DeleteRecord`].
pub fn remove_empty(cleanup: RecordCleanup) -> Result<(), SessionError> {
    let record = record_path()?;
    let content = match std::fs::read_to_string(&record) {
        Ok(content) => content,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(source) => {
            return Err(SessionError::Read {
                path: record,
                source,
            });
        }
    };
    let mut dirs: Vec<&Path> =
        content.lines().filter(|line| !line.is_empty()).map(Path::new).collect();
    // A deeper directory has to go before its parent can be empty.
    dirs.sort_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for dir in dirs {
        // A directory that isn't empty, or that is gone already, fails to go, and stays.
        let _ = std::fs::remove_dir(dir);
    }
    if cleanup == RecordCleanup::KeepRecord {
        return Ok(());
    }
    match std::fs::remove_file(&record) {
        Err(source) if source.kind() != io::ErrorKind::NotFound => Err(SessionError::Write {
            path: record,
            source,
        }),
        _ => Ok(()),
    }
}

fn record_path() -> Result<PathBuf, SessionError> {
    Ok(atuin_common::dirs::try_desktop_capture_dir()?.joined(RECORD))
}

/// Appends `dirs` to the record, which only the user can read. A directory whose path isn't
/// UTF-8 or contains a line break stays out of the record, so removal leaves that directory.
fn note(record: &Path, dirs: &[PathBuf]) -> io::Result<()> {
    use std::io::Write as _;

    let mut recordable = dirs
        .iter()
        .filter_map(|dir| dir.to_str())
        .filter(|dir| !dir.contains(['\n', '\r']))
        .peekable();
    if recordable.peek().is_none() {
        return Ok(());
    }
    if let Some(parent) = record.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(record)?;
    for dir in recordable {
        writeln!(file, "{dir}")?;
    }
    Ok(())
}

/// Creates the directories with the permissions that the user's umask leaves, because Atuin
/// itself runs with a umask that leaves only the owner any access.
#[cfg(unix)]
fn create_dirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    use atuin_common::os::umask::Umask;

    /// The umask of a process that didn't install one of its own, such as a test.
    const USUAL_UMASK: u32 = 0o022;
    let umask = Umask::original().map_or(USUAL_UMASK, Umask::bits);
    atuin_common::fs::create_dir_all_with_mode(dir, 0o777 & !umask)
}

/// Creates the directories without noting them, because desktop capture runs only on Unix.
#[cfg(not(unix))]
fn create_dirs(dir: &Path) -> io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir).map(|()| Vec::new())
}

#[cfg(test)]
mod tests {
    use atuin_common::env::MockEnv;
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::*;

    struct Home {
        dir: TempDir,
        _env: MockEnv,
    }

    #[fixture]
    fn home() -> Home {
        let dir = tempfile::tempdir().unwrap();
        let env = MockEnv::install();
        env.set("HOME", dir.path());
        Home { dir, _env: env }
    }

    /// Repeated `create` calls record created directories once, `KeepRecord` leaves the record on
    /// disk when a directory is still non-empty, and `DeleteRecord` cleans up the rest and deletes
    /// the record.
    #[cfg(unix)]
    #[rstest]
    fn repeated_create_and_remove_empty_cleans_up_after_retry(home: Home) {
        let autostart = home.dir.path().join(".config/autostart");
        let env_dir = home.dir.path().join(".config/environment.d");

        create(&autostart).unwrap();
        create(&autostart).unwrap();
        create(&env_dir).unwrap();
        let record = record_path().unwrap();
        assert!(record.exists());

        let blocker = autostart.join("keep");
        std::fs::write(&blocker, "user").unwrap();

        remove_empty(RecordCleanup::KeepRecord).unwrap();
        assert!(!env_dir.exists());
        assert!(autostart.exists());
        assert!(record.exists());

        std::fs::remove_file(&blocker).unwrap();

        remove_empty(RecordCleanup::DeleteRecord).unwrap();
        assert!(!autostart.exists());
        assert!(!home.dir.path().join(".config").exists());
        assert!(!record.exists());

        // A second removal when the record is gone is a no-op.
        remove_empty(RecordCleanup::DeleteRecord).unwrap();
    }

    /// Paths containing LF or CR are omitted from the line-based record so they cannot corrupt it.
    #[rstest]
    fn note_skips_paths_with_line_breaks() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("login-directories");

        note(&record, &[
            PathBuf::from("/tmp/good"),
            PathBuf::from("/tmp/bad\nlf"),
            PathBuf::from("/tmp/bad\rcr"),
        ])
        .unwrap();

        assert_eq!(std::fs::read_to_string(&record).unwrap(), "/tmp/good\n");
    }

    /// When every path has a line break, `note` does not create an empty record file.
    #[rstest]
    fn note_skips_creating_record_when_all_paths_have_line_breaks() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("login-directories");

        note(&record, &[PathBuf::from("/tmp/bad\nlf"), PathBuf::from("/tmp/bad\rcr")]).unwrap();

        assert!(!record.exists());
    }

    /// Creating a directory whose path contains a line break leaves it unrecorded so removal does
    /// not misparse lines into unrelated paths.
    #[cfg(unix)]
    #[rstest]
    #[case::lf("a\nb")]
    #[case::cr("a\rb")]
    fn create_ignores_newline_containing_paths(home: Home, #[case] bad_name: &str) {
        let sibling = home.dir.path().join("a");
        std::fs::create_dir(&sibling).unwrap();
        let target = home.dir.path().join(bad_name).joined("child");

        create(&target).unwrap();
        assert!(target.is_dir());
        assert!(!record_path().unwrap().exists());

        remove_empty(RecordCleanup::DeleteRecord).unwrap();
        assert!(sibling.is_dir());
        assert!(target.is_dir());
    }
}
