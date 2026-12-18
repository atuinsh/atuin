//! Moving and removing the files of SQLite databases.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Removes the SQLite database at `path` along with its `-wal` and `-shm` files.
///
/// Missing files are ignored. Removal failures are logged as warnings so that callers can
/// continue.
pub async fn remove_database_files(path: &Path) {
    let mut file = OsString::with_capacity(path.as_os_str().len() + 4);
    for suffix in ["-wal", "-shm", ""] {
        file.clear();
        file.push(path);
        file.push(suffix);
        match tokio::fs::remove_file(&file).await {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {
                tracing::debug!(
                    path = %Path::new(&file).display(),
                    "database file was already absent"
                );
            }
            Err(err) => {
                tracing::warn!(
                    ?err,
                    path = %Path::new(&file).display(),
                    "failed to remove database file"
                );
            }
        }
    }
}

/// The highest number that [`move_database_into`] appends to a file name.
const MAX_NUMBERED_NAME: u32 = 1000;

/// The files that SQLite keeps beside a database in write-ahead log mode.
const COMPANION_SUFFIXES: [&str; 2] = ["-wal", "-shm"];

/// Moves the SQLite database at `path`, with its `-wal` and `-shm` files, into `dir`.
///
/// Creates `dir` if necessary. Nothing in `dir` is overwritten. If `dir` already holds the file
/// name of the database or of one of its companions, the moved files get a numbered name. For
/// example, `history.db` becomes `history-2.db`. A dangling symlink in `dir` counts as taken.
///
/// Returns the new path of the database, or `None` if nothing exists at `path`. A symlink at `path`
/// moves as a symlink.
///
/// The `-wal` and `-shm` files move first, so that SQLite never finds them at `path` without the
/// database that owns them. If the moves stop partway, the database stays at `path` until a later
/// call moves it. The later call can pick a numbered name, because a companion that moved earlier
/// holds the first name.
// TODO: On Windows, a rename fails if another process has the file open.
pub async fn move_database_into(path: &Path, dir: &Path) -> std::io::Result<Option<PathBuf>> {
    if !exists(path).await? {
        return Ok(None);
    }

    create_private_dir(dir).await?;
    let target = first_free_name(path, dir).await?;

    let mut from = OsString::with_capacity(path.as_os_str().len() + 4);
    let mut to = OsString::with_capacity(target.as_os_str().len() + 4);
    for suffix in COMPANION_SUFFIXES {
        from.clear();
        from.push(path);
        from.push(suffix);
        if exists(Path::new(&from)).await? {
            to.clear();
            to.push(&target);
            to.push(suffix);
            tokio::fs::rename(&from, &to).await?;
        }
    }
    tokio::fs::rename(path, &target).await?;

    Ok(Some(target))
}

/// Checks whether anything exists at `path`, including a dangling symlink.
async fn exists(path: &Path) -> std::io::Result<bool> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

async fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = tokio::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(dir).await
}

/// Finds the first path in `dir` that is free for the database at `path` and for its companions.
async fn first_free_name(path: &Path, dir: &Path) -> std::io::Result<PathBuf> {
    let file_name = path.file_name().ok_or_else(|| {
        std::io::Error::new(ErrorKind::InvalidInput, "the database path doesn't end in a file name")
    })?;
    let stem = path.file_stem().unwrap_or(file_name);

    let mut candidate = dir.join(file_name);
    let mut name = OsString::new();
    let mut scratch = OsString::new();
    for number in 1..=MAX_NUMBERED_NAME {
        if number > 1 {
            name.clear();
            name.push(stem);
            let _ = write!(name, "-{number}");
            if let Some(extension) = path.extension() {
                name.push(".");
                name.push(extension);
            }
            candidate.set_file_name(&name);
        }

        if !is_taken(&candidate, &mut scratch).await? {
            return Ok(candidate);
        }
    }

    Err(std::io::Error::new(
        ErrorKind::AlreadyExists,
        format!("{} holds {MAX_NUMBERED_NAME} copies of {}", dir.display(), file_name.display()),
    ))
}

/// Checks whether `candidate` or one of its companion files exists.
///
/// `scratch` is a buffer that the function reuses for the names of the companions.
async fn is_taken(candidate: &Path, scratch: &mut OsString) -> std::io::Result<bool> {
    if exists(candidate).await? {
        return Ok(true);
    }
    for suffix in COMPANION_SUFFIXES {
        scratch.clear();
        scratch.push(candidate);
        scratch.push(suffix);
        if exists(Path::new(scratch)).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use pretty_assertions::assert_eq;
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::{move_database_into, remove_database_files};

    #[fixture]
    fn tmp() -> TempDir {
        tempfile::tempdir().unwrap()
    }

    fn legacy(tmp: &TempDir) -> PathBuf {
        tmp.path().join("legacy")
    }

    fn write(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    #[rstest]
    #[tokio::test]
    async fn remove_database_files_unlinks_db_and_wal_siblings(tmp: TempDir) {
        let db_path = tmp.path().join("kv.db");
        let wal_path = tmp.path().join("kv.db-wal");
        let shm_path = tmp.path().join("kv.db-shm");
        let keep_path = tmp.path().join("records.db");

        for file in [&db_path, &wal_path, &shm_path, &keep_path] {
            std::fs::write(file, b"data").unwrap();
        }

        remove_database_files(&db_path).await;

        assert!(!db_path.exists());
        assert!(!wal_path.exists());
        assert!(!shm_path.exists());
        assert!(keep_path.exists());

        // Calling again when files are already absent completes cleanly.
        remove_database_files(&db_path).await;
    }

    #[rstest]
    #[tokio::test]
    async fn moves_the_database_with_its_wal_and_shm(tmp: TempDir) {
        let db = write(tmp.path(), "history.db", "db");
        let wal = write(tmp.path(), "history.db-wal", "wal");
        let shm = write(tmp.path(), "history.db-shm", "shm");
        let dir = legacy(&tmp);

        let moved = move_database_into(&db, &dir).await.unwrap();

        assert_eq!(moved, Some(dir.join("history.db")));
        assert_eq!(std::fs::read_to_string(dir.join("history.db")).unwrap(), "db");
        assert_eq!(std::fs::read_to_string(dir.join("history.db-wal")).unwrap(), "wal");
        assert_eq!(std::fs::read_to_string(dir.join("history.db-shm")).unwrap(), "shm");
        assert!(!db.exists() && !wal.exists() && !shm.exists());
    }

    #[rstest]
    #[case::extension("history.db", &["history.db"], "history-2.db")]
    #[case::second_number("history.db", &["history.db", "history-2.db"], "history-3.db")]
    #[case::no_extension("history", &["history"], "history-2")]
    #[tokio::test]
    async fn numbers_the_name_when_the_folder_holds_it(
        tmp: TempDir,
        #[case] name: &str,
        #[case] taken: &[&str],
        #[case] numbered: &str,
    ) {
        let db = write(tmp.path(), name, "new");
        let dir = legacy(&tmp);
        std::fs::create_dir(&dir).unwrap();
        for taken_name in taken {
            write(&dir, taken_name, "old");
        }

        let moved = move_database_into(&db, &dir).await.unwrap();

        assert_eq!(moved, Some(dir.join(numbered)));
        for taken_name in taken {
            assert_eq!(std::fs::read_to_string(dir.join(taken_name)).unwrap(), "old");
        }
        assert_eq!(std::fs::read_to_string(dir.join(numbered)).unwrap(), "new");
    }

    #[rstest]
    #[tokio::test]
    async fn a_companion_in_the_folder_counts_as_taken(tmp: TempDir) {
        let db = write(tmp.path(), "history.db", "new");
        let dir = legacy(&tmp);
        std::fs::create_dir(&dir).unwrap();
        write(&dir, "history.db-wal", "old");

        let moved = move_database_into(&db, &dir).await.unwrap();

        assert_eq!(moved, Some(dir.join("history-2.db")));
        assert_eq!(std::fs::read_to_string(dir.join("history.db-wal")).unwrap(), "old");
    }

    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn a_dangling_symlink_in_the_folder_counts_as_taken(tmp: TempDir) {
        let db = write(tmp.path(), "history.db", "new");
        let dir = legacy(&tmp);
        std::fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("missing"), dir.join("history.db")).unwrap();

        let moved = move_database_into(&db, &dir).await.unwrap();

        assert_eq!(moved, Some(dir.join("history-2.db")));
        assert!(dir.join("history.db").symlink_metadata().unwrap().is_symlink());
    }

    #[rstest]
    #[tokio::test]
    async fn returns_none_when_the_database_is_missing(tmp: TempDir) {
        let dir = legacy(&tmp);

        let moved = move_database_into(&tmp.path().join("history.db"), &dir).await.unwrap();

        assert_eq!(moved, None);
        assert!(!dir.exists());
    }

    #[rstest]
    #[tokio::test]
    async fn moves_a_database_without_companions(tmp: TempDir) {
        let db = write(tmp.path(), "history.db", "db");
        let dir = legacy(&tmp);

        let moved = move_database_into(&db, &dir).await.unwrap();

        assert_eq!(moved, Some(dir.join("history.db")));
        assert!(!db.exists());
        assert!(!dir.join("history.db-wal").exists());
        assert!(!dir.join("history.db-shm").exists());
    }

    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn creates_the_folder_private(tmp: TempDir) {
        use std::os::unix::fs::PermissionsExt as _;

        let db = write(tmp.path(), "history.db", "db");
        let dir = legacy(&tmp);

        move_database_into(&db, &dir).await.unwrap();

        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn moves_a_symlink_as_a_link(tmp: TempDir) {
        let target = write(tmp.path(), "real.db", "db");
        let link = tmp.path().join("history.db");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let dir = legacy(&tmp);

        let moved = move_database_into(&link, &dir).await.unwrap().unwrap();

        assert!(moved.symlink_metadata().unwrap().is_symlink());
        assert!(link.symlink_metadata().is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "db");
    }
}
