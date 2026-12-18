//! Classification of the errors that SQLite reports through `rusqlite`.

use std::path::Path;

/// Whether `err` reports that SQLite couldn't open `path` because the file at `path` doesn't exist.
///
/// Returns `false` if this process can't check whether the file exists. For example, a folder on
/// `path` can deny this process access.
pub fn is_missing_file_error(err: &rusqlite::Error, path: &Path) -> bool {
    err.sqlite_error_code() == Some(rusqlite::ErrorCode::CannotOpen)
        && matches!(path.try_exists(), Ok(false))
}

/// Whether `err` reports that a file isn't an SQLite database, or that the database is corrupt.
pub fn is_corrupt_sqlite_error(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt)
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use rstest::rstest;
    use rusqlite::{Connection, OpenFlags};

    use super::is_missing_file_error;

    fn open_read_only(path: &Path) -> rusqlite::Error {
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .expect_err("the open must fail")
    }

    #[rstest]
    fn a_file_that_doesnt_exist_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.db");

        let err = open_read_only(&path);

        assert!(is_missing_file_error(&err, &path), "{err}");
    }

    /// What a test denies this process access to.
    #[cfg(unix)]
    #[derive(Clone, Copy, Debug)]
    enum Denied {
        /// The database file.
        File,
        /// The folder that holds the database file.
        Folder,
    }

    /// Gives the owner access to `path` again when dropped, so that the temporary folder can be
    /// removed.
    #[cfg(unix)]
    struct RestoreAccess<'a>(&'a Path);

    #[cfg(unix)]
    impl Drop for RestoreAccess<'_> {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;

            let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    /// A file that exists counts as present, even if this process can't open the file or can't
    /// search the folder that holds the file.
    #[cfg(unix)]
    #[rstest]
    #[case::file(Denied::File)]
    #[case::folder(Denied::Folder)]
    fn a_file_without_access_is_present(#[case] denied: Denied) {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("data");
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("history.db");
        std::fs::write(&path, b"").unwrap();
        let locked = match denied {
            Denied::File => &path,
            Denied::Folder => &folder,
        };
        std::fs::set_permissions(locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let _restore = RestoreAccess(locked);
        if std::fs::File::open(&path).is_ok() {
            // The mode doesn't stop root, so SQLite can open the file here.
            return;
        }

        let err = open_read_only(&path);

        assert!(!is_missing_file_error(&err, &path), "{err}");
    }
}
